// SPDX-License-Identifier: GPL-3.0-or-later
//! Executes the user's confirmed selection. Every path is re-validated right before removal.

use crate::fsx::{self, path_size};
use crate::model::{Action, Ctx, Item, Marker, Shared, Status};
use crate::{t, tf};
use crate::scan::{rel, OFFLOAD_MARKER};
use crate::undo::{self, Kind};
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use sysinfo::Pid;

/// Returns Err(reason) when a path must not be removed.
pub fn check_path(ctx: &Ctx, p: &Path, m: &Marker, in_use: &[(PathBuf, String)]) -> Result<(), String> {
    if !p.is_absolute() || p.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(t!("actions.invalid_path").into());
    }
    let bases = [&ctx.home, &ctx.local, &ctx.roaming, &ctx.temp];
    if !bases.iter().any(|b| p.starts_with(b)) {
        return Err(t!("actions.outside_user_folders").into());
    }
    let forbidden = [
        ctx.home.clone(),
        ctx.local.clone(),
        ctx.roaming.clone(),
        ctx.temp.clone(),
        ctx.home.join("AppData"),
        ctx.home.join("Documents"),
        ctx.home.join("Desktop"),
        ctx.home.join("Downloads"),
    ];
    if forbidden.iter().any(|f| f == p) {
        return Err(t!("actions.protected_root_folder").into());
    }
    let md = std::fs::symlink_metadata(p).map_err(|_| t!("actions.no_longer_exists").to_string())?;
    // A single synced file that is on this disk (a duplicate in OneDrive) may go; every other
    // reparse point, and every folder that is one, stays.
    if fsx::is_cloud_only(&md) || (fsx::is_reparse(&md) && !(md.is_file() && fsx::is_synced_local(&md))) {
        return Err(t!("actions.link_junction_symlink").into());
    }
    if p.ancestors().any(|a| a.join(OFFLOAD_MARKER).exists()) {
        return Err(t!("actions.inside_offloaded_folder").into());
    }
    let ok = match m {
        Marker::None => true,
        Marker::Parent(fs) => p.parent().map(|d| fs.iter().any(|f| d.join(f).exists())).unwrap_or(false),
        Marker::ParentExt(exts) => p
            .parent()
            .and_then(|d| std::fs::read_dir(d).ok())
            .map(|rd| rd.flatten().any(|e| e.path().extension().map(|x| exts.iter().any(|y| x.eq_ignore_ascii_case(y))).unwrap_or(false)))
            .unwrap_or(false),
        Marker::Inside(f) => p.join(f).exists(),
        Marker::AppClosed(_) => true,
    };
    if !ok {
        return Err(t!("actions.its_marker_file_gone_folder").into());
    }
    if let Marker::AppClosed(names) = m {
        // `who` is "name (PID n)"
        if let Some((_, who)) = in_use.iter().find(|(_, who)| names.iter().any(|n| who.to_lowercase().starts_with(&format!("{n} (")))) {
            return Err(tf!("actions.close_app_first", who = who));
        }
    }
    let pl = lower(p);
    if let Some((_, who)) = in_use.iter().find(|(d, _)| d.starts_with(&pl)) {
        return Err(tf!("actions.in_use_by", who = who));
    }
    Ok(())
}

/// Windows paths are case-insensitive: compare lowercased.
fn lower(p: &Path) -> PathBuf {
    PathBuf::from(p.to_string_lossy().to_lowercase())
}

/// (exe/cwd path, "name (PID n)") of every running process: a folder holding a running program is skipped.
fn running_paths() -> Vec<(PathBuf, String)> {
    let s = crate::procs::snapshot();
    let mut v = Vec::new();
    for (pid, p) in s.processes() {
        let who = format!("{} (PID {})", p.name().to_string_lossy(), pid);
        if let Some(e) = p.exe() {
            v.push((lower(e), who.clone()));
        }
        if let Some(c) = p.cwd() {
            v.push((lower(c), who));
        }
    }
    v
}

/// Size and modification time are still what the scan saw.
fn unchanged(it: &Item) -> bool {
    match std::fs::metadata(&it.paths[0]) {
        Ok(md) => md.len() == it.bytes && fsx::touched(&md) == it.newest,
        Err(_) => false,
    }
}

fn kill_tree(pid: u32) -> Result<(), String> {
    #[cfg(windows)]
    let out = Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"]).output().map_err(|e| e.to_string())?;
    // children first (pkill -P), then the process itself
    #[cfg(not(windows))]
    let out = {
        let _ = Command::new("pkill").args(["-TERM", "-P", &pid.to_string()]).output();
        Command::new("kill").args(["-TERM", &pid.to_string()]).output().map_err(|e| e.to_string())?
    };
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stdout).trim().to_string() + String::from_utf8_lossy(&out.stderr).trim())
    }
}

fn finish(sh: &Shared, ctx: &Ctx, it: &Item, st: Status) {
    let line = match &st {
        Status::Done(b) => format!("OK   {:?} {} | {} | freed {}", it.action, it.title, it.detail, fsx::human(*b)),
        Status::Failed(e) => format!("FAIL {:?} {} | {} | {}", it.action, it.title, it.detail, e.split_whitespace().collect::<Vec<_>>().join(" ")),
        Status::Pending => return,
    };
    fsx::log_line(&ctx.logdir, &line);
    sh.del_results.lock().unwrap().push((it.id, st));
    sh.del_done.fetch_add(1, Ordering::Relaxed);
}

pub fn run(ctx: Arc<Ctx>, sh: Arc<Shared>, items: Vec<Item>) {
    sh.del_results.lock().unwrap().clear();
    sh.del_kept.lock().unwrap().clear();
    sh.del_total.store(items.len(), Ordering::Relaxed);
    sh.del_done.store(0, Ordering::Relaxed);
    sh.del_running.store(true, Ordering::Relaxed);
    std::thread::spawn(move || {
        *sh.del_current.lock().unwrap() = t!("actions.checking_running_processes").into();
        // every path this run changes goes to the undo journal under one session id
        let session = undo::now();
        let in_use = if ctx.test { vec![] } else { running_paths() };
        let ctr = AtomicU64::new(0);

        let keep_logins = !sh.drop_logins.load(Ordering::Relaxed);
        let allow_personal = sh.allow_personal.load(Ordering::Relaxed);
        let mut kept = 0u64;
        sh.kept_logins.store(0, Ordering::Relaxed);
        // macOS: view only until it has been tried on a real Mac
        let (items, refused): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|_| !cfg!(target_os = "macos"));
        for it in &refused {
            finish(&sh, &ctx, it, Status::Failed(t!("actions.view_only_on_macos").into()));
        }
        let (items, refused): (Vec<Item>, Vec<Item>) = items.into_iter().partition(|i| !i.personal || allow_personal);
        for it in &refused {
            finish(&sh, &ctx, it, Status::Failed(t!("actions.personal_data_not_allowed_yet").into()));
        }

        // Recycle Bin: one shell call for all files (much faster than one by one)
        let trash: Vec<&Item> = items.iter().filter(|i| i.action == Action::Trash).collect();
        if !trash.is_empty() {
            *sh.del_current.lock().unwrap() = tf!("actions.moving_items_recycle_bin", count = trash.len());
            let mut ok_paths = Vec::new();
            // non-duplicate items (several paths each): every path is checked on its own
            let mut multi: Vec<(&Item, Vec<PathBuf>)> = Vec::new();
            for it in trash.iter().filter(|i| i.cat != crate::model::Cat::Dupes) {
                let ok: Vec<PathBuf> = it
                    .paths
                    .iter()
                    .filter(|p| check_path(&ctx, p, &Marker::None, &in_use).is_ok() && !(keep_logins && p.file_name().map(fsx::is_login_data).unwrap_or(false)))
                    .cloned()
                    .collect();
                ok_paths.extend(ok.iter().cloned());
                multi.push((it, ok));
            }
            let trash: Vec<&Item> = trash.into_iter().filter(|i| i.cat == crate::model::Cat::Dupes).collect();
            // a duplicate group must keep at least one copy that is not being removed
            let all = sh.items.lock().unwrap().clone();
            let selected: std::collections::HashSet<usize> = trash.iter().map(|i| i.id).collect();
            for it in &trash {
                let survivors = all
                    .iter()
                    .filter(|o| o.cat == it.cat && o.group == it.group && o.group != 0 && !selected.contains(&o.id) && o.paths.first().map(|p| p.exists()).unwrap_or(false))
                    .count();
                let check = if it.group != 0 && survivors == 0 {
                    Err(t!("actions.every_copy_group_selected_at").to_string())
                } else if !unchanged(it) {
                    Err(t!("actions.file_changed_since_scan_scan").to_string())
                } else {
                    check_path(&ctx, &it.paths[0], &Marker::None, &in_use)
                };
                match check {
                    Ok(()) => ok_paths.push(it.paths[0].clone()),
                    Err(e) => finish(&sh, &ctx, it, Status::Failed(e)),
                }
            }
            let res = fsx::trash(&ok_paths);
            for (it, _) in &multi {
                for (p, s) in it.paths.iter().zip(&it.sizes) {
                    if ok_paths.contains(p) && !p.exists() {
                        undo::record(&ctx, session, Kind::Trash, *s, &p.to_string_lossy());
                    }
                }
            }
            for it in &trash {
                if ok_paths.contains(&it.paths[0]) && !it.paths[0].exists() {
                    undo::record(&ctx, session, Kind::Trash, it.bytes, &it.paths[0].to_string_lossy());
                }
            }
            for (it, ok) in &multi {
                let freed: u64 = it.paths.iter().zip(&it.sizes).filter(|(p, _)| ok.contains(p) && !p.exists()).map(|(_, s)| *s).sum();
                let st = if freed > 0 || it.paths.is_empty() { Status::Done(freed) } else { Status::Failed(res.clone().err().unwrap_or(t!("actions.nothing_could_moved").into())) };
                finish(&sh, &ctx, it, st);
            }
            for it in &trash {
                if !ok_paths.contains(&it.paths[0]) {
                    continue;
                }
                let st = if !it.paths[0].exists() { Status::Done(it.bytes) } else { Status::Failed(res.clone().err().unwrap_or(t!("actions.could_not_moved").into())) };
                finish(&sh, &ctx, it, st);
            }
        }

        for it in items.iter().filter(|i| i.action != Action::Trash) {
            *sh.del_current.lock().unwrap() = format!("{} — {}", it.action.label(), it.title);
            let st = match it.action {
                Action::LmStudioRm if crate::platform::ai_tools::LmStudioModel::app_running(&in_use) => {
                    Status::Failed(t!("actions.lm_studio_running_may_hold").into())
                }
                // a model folder is removed whole, like any cache folder
                Action::Delete | Action::LmStudioRm | Action::HfCacheRm => {
                    let (mut freed, mut removed, mut errs) = (0u64, false, Vec::new());
                    for (i, p) in it.paths.iter().enumerate() {
                        let m = it.markers.get(i).cloned().unwrap_or(Marker::None);
                        if let Err(e) = check_path(&ctx, p, &m, &in_use) {
                            errs.push(format!("{}: {e}", rel(&ctx, p)));
                            continue;
                        }
                        // what the scan said comes free; less than the size when files are shared by hard links
                        let before = it.sizes.get(i).copied().unwrap_or(0);
                        let size = path_size(p, &ctr).bytes;
                        // browser/Electron/AI-tool caches and temp may hold cookies/tokens; package caches and
                        // dev build folders never do (and are full of files named tokens.py, sessions.js...)
                        // (model folders hold no logins; skipping files there would leave a broken model)
                        let guarded = it.action == Action::Delete && matches!(it.cat, crate::model::Cat::Ai | crate::model::Cat::Temp);
                        let r = if keep_logins && guarded { fsx::remove_keeping_logins(p, &mut kept) } else { fsx::remove_path(p) };
                        let left = if p.exists() { path_size(p, &ctr).bytes } else { 0 };
                        let got = if left == 0 { before } else { before.min(size.saturating_sub(left)) };
                        let went = left < size || !p.exists();
                        freed += got;
                        removed |= went;
                        // a folder of shared files may free nothing, but it is gone all the same
                        if went {
                            undo::record(&ctx, session, Kind::Delete, got, &p.to_string_lossy());
                        }
                        if let Err(e) = r {
                            if left > 0 {
                                // name the programs that kept files open, when that is why
                                let e = crate::platform::lockers::why_left(p).unwrap_or(e);
                                errs.push(tf!("actions.could_not_deleted", path = rel(&ctx, p), size = fsx::human(left), e = e));
                            }
                        }
                    }
                    if errs.is_empty() {
                        Status::Done(freed)
                    } else if removed {
                        fsx::log_line(&ctx.logdir, &format!("PART {} | {}", it.title, errs.join("; ")));
                        sh.del_kept.lock().unwrap().push((it.id, errs.iter().take(2).cloned().collect::<Vec<_>>().join("; ")));
                        Status::Done(freed)
                    } else {
                        Status::Failed(errs.into_iter().take(3).collect::<Vec<_>>().join("; "))
                    }
                }
                Action::Kill => {
                    let s = crate::procs::snapshot();
                    let protect = crate::procs::protected_pids(&s);
                    // only a process with the same PID *and* start time as at scan time (PIDs get reused)
                    let errs: Vec<String> = it
                        .pids
                        .iter()
                        .zip(it.starts.iter().chain(std::iter::repeat(&0)))
                        .filter(|(p, st)| s.process(Pid::from_u32(**p)).map(|x| x.start_time() == **st).unwrap_or(false))
                        .filter_map(|(p, _)| if protect.contains(p) { Some(tf!("actions.pid_protected", p = p)) } else { kill_tree(*p).err() })
                        .collect();
                    if errs.is_empty() { Status::Done(it.bytes) } else { Status::Failed(errs.into_iter().take(2).collect::<Vec<_>>().join("; ")) }
                }
                Action::EmptyBin => match fsx::empty_recycle_bin() {
                    Ok(()) => Status::Done(it.bytes),
                    Err(e) => Status::Failed(e),
                },
                Action::WslShutdown => match Command::new("wsl").arg("--shutdown").status() {
                    Ok(s) if s.success() => Status::Done(it.bytes),
                    Ok(s) => Status::Failed(tf!("actions.wsl_shutdown_exited_code", code = format!("{:?}", s.code()))),
                    Err(e) => Status::Failed(e.to_string()),
                },
                Action::Trash | Action::Review => continue,
            Action::DockerPruneBuild | Action::DockerPruneImages | Action::DockerPruneContainers => {
                let freed = match it.action {
                    Action::DockerPruneBuild => crate::platform::docker::PruneWhat::BuildCache.prune(),
                    Action::DockerPruneImages => crate::platform::docker::PruneWhat::DanglingImages.prune(),
                    Action::DockerPruneContainers => crate::platform::docker::PruneWhat::StoppedContainers.prune(),
                    _ => Ok(0),
                };
                match freed {
                    Ok(b) => Status::Done(b),
                    Err(e) => Status::Failed(e),
                }
            }
            Action::CompactVhdx => {
                let vhdx_path = it.paths.first();
                if vhdx_path.is_none() {
                    Status::Failed(t!("actions.no_vhdx_path").into())
                } else {
                    let distros = crate::platform::wsl::list_distros();
                    let distro = distros.iter().find(|d| d.vhdx == *vhdx_path.unwrap());
                    if let Some(d) = distro {
                        *sh.del_current.lock().unwrap() = tf!("actions.compacting_vhdx_fstrim_shut_down", name = d.name);
                        match crate::platform::compact::compact_vhdx(d) {
                            Ok(r) => {
                                fsx::log_line(
                                    &ctx.logdir,
                                    &format!(
                                        "VHDX {} | file before {} B, after {} B | used inside {} | method: {}{}",
                                        d.name,
                                        r.file_size_before,
                                        r.file_size_after,
                                        r.used.map(|u| format!("{u} B")).unwrap_or_else(|| "?".into()),
                                        r.method,
                                        r.sparse_hint.map(|h| format!(" | hint: {h}")).unwrap_or_default()
                                    ),
                                );
                                Status::Done(r.file_size_before.saturating_sub(r.file_size_after))
                            }
                            Err(e) => Status::Failed(e),
                        }
                    } else {
                        Status::Failed(t!("actions.matching_wsl_distro_not_found").into())
                    }
                }
            }
            Action::OllamaRm => {
                // ask ollama again: the model must still be listed under the same manifest path
                let models = crate::platform::ai_tools::OllamaModel::list_all();
                match models.iter().find(|m| it.paths.first() == Some(&m.path)) {
                    Some(m) => match m.remove() {
                        Ok(b) => Status::Done(b),
                        Err(e) => Status::Failed(e),
                    },
                    None => Status::Failed(t!("actions.ollama_no_longer_lists_this").into()),
                }
            }
            };
            // path-based actions were recorded per path above
            if let Status::Done(b) = st {
                if !matches!(it.action, Action::Delete | Action::LmStudioRm | Action::HfCacheRm) {
                    undo::record(&ctx, session, Kind::Other(format!("{:?}", it.action)), b, &it.title);
                }
            }
            finish(&sh, &ctx, it, st);
        }
        sh.kept_logins.store(kept, Ordering::Relaxed);
        if kept > 0 {
            fsx::log_line(&ctx.logdir, &format!("KEEP kept {kept} login/session/history entries"));
        }
        *sh.del_current.lock().unwrap() = String::new();
        sh.del_running.store(false, Ordering::Relaxed);
    });
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::time::{Duration, Instant};

    /// Gone, or a zombie waiting to be reaped by init.
    fn ended(pid: &str) -> bool {
        std::fs::read_to_string(format!("/proc/{pid}/stat")).map(|s| s.rsplit(')').next().unwrap_or("").trim_start().starts_with('Z')).unwrap_or(true)
    }

    #[test]
    fn kill_tree_ends_the_children_too() {
        let mut parent = std::process::Command::new("sh").args(["-c", "sleep 100 & sleep 100 & wait"]).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let pid = parent.id();
        let out = std::process::Command::new("pgrep").args(["-P", &pid.to_string()]).output().unwrap();
        let kids: Vec<String> = String::from_utf8_lossy(&out.stdout).split_whitespace().map(str::to_string).collect();
        assert_eq!(kids.len(), 2, "test setup: two sleep children");
        super::kill_tree(pid).unwrap();
        let _ = parent.wait();
        let t = Instant::now();
        while !kids.iter().all(|k| ended(k)) && t.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(kids.iter().all(|k| ended(k)), "children still running: {kids:?}");
    }
}

#[cfg(test)]
mod marker_tests {
    use super::*;

    #[test]
    fn app_closed_marker_blocks_while_the_app_runs() {
        let root = std::env::temp_dir().join(format!("rebroom-marker-test-{}", std::process::id()));
        let home = root.join("fakehome");
        let ctx = Ctx::new(Some(home.clone()));
        let dir = ctx.temp.join("vscode-stable-user-x64");
        std::fs::create_dir_all(&dir).unwrap();
        let m = Marker::AppClosed(&["code.exe"]);
        let other = vec![(PathBuf::from("c:\\elsewhere\\codex.exe"), "codex.exe (PID 7)".to_string())];
        assert!(check_path(&ctx, &dir, &m, &other).is_ok(), "a similar name does not count");
        let code = vec![(PathBuf::from("c:\\programs\\vs code\\code.exe"), "Code.exe (PID 42)".to_string())];
        let err = check_path(&ctx, &dir, &m, &code).unwrap_err();
        assert!(err.contains("Code.exe (PID 42)"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
