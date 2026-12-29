// SPDX-License-Identifier: GPL-3.0-or-later
//! Scanners for each category. All are read-only; they only push `Item`s into `Shared`.

use crate::fsx::{self, dir_size, dir_size_linked, older_children, Agg};
use crate::{t, tf};
use crate::model::{Action, Cat, Ctx, Item, Marker, Shared};
use crate::platform::{compact, docker, paths};
use crate::platform::wsl;
use rayon::prelude::*;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Marker file of a folder whose contents were moved to another disk: only a skeleton is left,
/// and it must never be touched.
pub const OFFLOAD_MARKER: &str = "_DATA-ON-SSD.offloaded-to-ssd.txt";
const TEMP_DAYS: u64 = 7;

/// Folders in the home directory that are not project trees (caches are handled in other tabs).
const HOME_SKIP: &[&str] = &[
    "appdata", ".cargo", ".rustup", ".nuget", ".gradle", ".m2", ".npm", ".cache", ".vscode", ".cursor",
    ".windsurf", ".claude", ".codex", ".ollama", ".lmstudio", ".bun", "go", "scoop", ".docker", ".android",
];
/// Linux/macOS home folders that hold app data and caches, not projects.
const HOME_SKIP_UNIX: &[&str] = &[".local", ".config", ".nvm", ".pyenv", ".vscode-server", "library", "snap"];
const NEVER_DESCEND: &[&str] = &[".git", ".hg", ".svn", "$recycle.bin", "system volume information"];
const DOTNET_EXT: &[&str] = &["csproj", "vbproj", "fsproj"];

pub fn start(ctx: Arc<Ctx>, sh: Arc<Shared>) {
    *sh.started.lock().unwrap() = Some(Instant::now());
    sh.complete.store(false, Ordering::Release);
    // the whole-disk walk is not part of a scan: it takes much longer and runs only when asked for
    let cats = Cat::ALL.into_iter().filter(|c| *c != Cat::Disk);
    sh.scans_left.store(cats.clone().count(), Ordering::Release);
    crate::scan_cache::begin(ctx.logdir.join("scan-cache.tsv"));
    for c in cats {
        let (ctx, sh) = (ctx.clone(), sh.clone());
        std::thread::spawn(move || {
            // A panicking scanner must still count down, or the whole app would wait forever.
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match c {
                Cat::Dev => scan_dev(&ctx, &sh),
                Cat::Tools => scan_tools(&ctx, &sh),
                Cat::Ai => scan_ai(&ctx, &sh),
                Cat::Temp => scan_temp(&ctx, &sh),
                Cat::Dupes => crate::dupes::scan(&ctx, &sh),
                Cat::Ram => crate::procs::scan(&ctx, &sh),
                Cat::Disk => {}
            }));
            if run.is_err() {
                fsx::log_line(&ctx.logdir, &format!("ERROR scanner {c:?} panicked; its results are incomplete"));
            }
            sh.done[c as usize].store(true, Ordering::Relaxed);
            if sh.scans_left.fetch_sub(1, Ordering::AcqRel) == 1 {
                if let Some((hits, misses)) = crate::scan_cache::finish() {
                    sh.cache_hits.store(hits, Ordering::Relaxed);
                    sh.cache_misses.store(misses, Ordering::Relaxed);
                }
                let t = sh.started.lock().unwrap().map(|s| s.elapsed().as_millis() as u64).unwrap_or(0);
                sh.elapsed_ms.store(t, Ordering::Relaxed);
                sh.complete.store(true, Ordering::Release);
            }
        });
    }
}

pub fn rel(ctx: &Ctx, p: &Path) -> String {
    let full = || {
        let s = p.display().to_string();
        // the verbatim prefix is a Windows API detail; the drive letter is what the user needs to see
        s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
    };
    p.strip_prefix(&ctx.home).map(|r| format!("~{}{}", std::path::MAIN_SEPARATOR, r.display())).unwrap_or_else(|_| full())
}

/// Joins a `/`-separated relative path (a literal in the tables below) on every platform.
fn join(base: &Path, sub: &str) -> PathBuf {
    sub.split('/').fold(base.to_path_buf(), |p, c| p.join(c))
}

// ---------------------------------------------------------------- dev artifacts

struct Hit {
    label: &'static str,
    note: &'static str,
    path: PathBuf,
    marker: Marker,
    agg: Agg,
}

/// Decide by MARKER, not by name alone. Returns (label, how to regenerate, marker to re-check).
pub fn classify(lname: &str, files: &HashSet<String>, exts: &HashSet<String>, p: &Path) -> Option<(&'static str, &'static str, Marker)> {
    let has = |f: &str| files.contains(f);
    let pkg = has("package.json");
    Some(match lname {
        "node_modules" if pkg => ("node_modules", t!("scan.reinstall_npm_pnpm_yarn_install"), Marker::Parent(&["package.json"])),
        "target" if has("cargo.toml") => ("Rust target", t!("scan.rebuild_cargo_build"), Marker::Parent(&["Cargo.toml"])),
        "bin" | "obj" if DOTNET_EXT.iter().any(|e| exts.contains(*e)) => (".NET bin/obj", t!("scan.rebuild_dotnet_build"), Marker::ParentExt(DOTNET_EXT)),
        "__pycache__" => ("__pycache__", t!("scan.python_recreates_when_run"), Marker::None),
        ".pytest_cache" | ".mypy_cache" | ".ruff_cache" => (t!("scan.pytest_mypy_ruff_cache"), t!("scan.tools_recreate"), Marker::None),
        ".tox" => (".tox", t!("scan.tox_recreates"), Marker::None),
        ".next" | ".nuxt" | ".turbo" | ".parcel-cache" | ".svelte-kit" | ".angular" if pkg => (t!("scan.js_build_cache"), t!("scan.rebuild_npm_run_build_dev"), Marker::Parent(&["package.json"])),
        ".gradle" if has("build.gradle") || has("build.gradle.kts") || has("settings.gradle") || has("settings.gradle.kts") => {
            (t!("scan.gradle_project"), t!("scan.gradle_recreates"), Marker::Parent(&["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"]))
        }
        _ => {
            if p.join("pyvenv.cfg").is_file() {
                ("Python venv", t!("scan.recreate_python_m_venv_uv"), Marker::Inside("pyvenv.cfg"))
            } else {
                return None;
            }
        }
    })
}

fn discover(ctx: &Ctx, dir: &Path, ctr: &AtomicU64, hits: &Mutex<Vec<Hit>>) {
    let rd = match fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return,
    };
    let mut files = HashSet::new();
    let mut exts = HashSet::new();
    let mut subs = Vec::new();
    let mut n = 0u64;
    for e in rd.flatten() {
        let md = match e.metadata() {
            Ok(m) => m,
            Err(_) => continue,
        };
        if fsx::is_reparse(&md) {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_lowercase();
        if md.is_dir() {
            subs.push((name, e.path()));
        } else {
            n += 1;
            if let Some(x) = Path::new(&name).extension() {
                exts.insert(x.to_string_lossy().to_string());
            }
            files.insert(name);
        }
    }
    ctr.fetch_add(n, Ordering::Relaxed);
    if files.contains(&OFFLOAD_MARKER.to_lowercase()) {
        return; // skeleton of an offloaded folder
    }
    let at_home = dir == ctx.home;
    let mut next = Vec::new();
    for (name, p) in subs {
        let home_skip = at_home && (HOME_SKIP.contains(&name.as_str()) || (cfg!(not(windows)) && HOME_SKIP_UNIX.contains(&name.as_str())));
        if NEVER_DESCEND.contains(&name.as_str()) || home_skip {
            continue;
        }
        if let Some((label, note, marker)) = classify(&name, &files, &exts, &p) {
            let agg = dir_size_linked(&p, ctr);
            hits.lock().unwrap().push(Hit { label, note, path: p, marker, agg });
        } else {
            next.push(p);
        }
    }
    next.par_iter().for_each(|p| discover(ctx, p, ctr, hits));
}

/// Group key: the project folder (up to 4 levels under home), so 40 scattered __pycache__ become one row.
fn project_key(ctx: &Ctx, artifact: &Path) -> String {
    let parent = artifact.parent().unwrap_or(artifact);
    match parent.strip_prefix(&ctx.home) {
        Ok(r) => {
            let comps: Vec<_> = r.components().take(4).map(|c| c.as_os_str().to_string_lossy().to_string()).collect();
            let sep = std::path::MAIN_SEPARATOR.to_string();
            format!("~{sep}{}", comps.join(&sep))
        }
        Err(_) => parent.display().to_string(),
    }
}

fn scan_dev(ctx: &Ctx, sh: &Shared) {
    let ctr = &sh.files[Cat::Dev as usize];
    sh.set_phase(Cat::Dev, t!("scan.searching_user_folder"));
    let hits = Mutex::new(Vec::new());
    discover(ctx, &ctx.home, ctr, &hits);
    let mut groups: BTreeMap<(String, &'static str), (Item, Vec<Agg>)> = BTreeMap::new();
    for h in hits.into_inner().unwrap() {
        if h.agg.bytes == 0 {
            continue;
        }
        let key = (project_key(ctx, &h.path), h.label);
        let e = groups.entry(key.clone()).or_insert_with(|| {
            let mut it = Item::new(Cat::Dev, h.label, Action::Delete);
            it.detail = key.0.clone();
            // ~\.something\... is an installed tool (skills venv, model runner...), not a project
            it.caution = h.path.strip_prefix(&ctx.home).ok().and_then(|r| r.components().next()).map(|c| c.as_os_str().to_string_lossy().starts_with('.')).unwrap_or(false);
            it.note = if it.caution {
                tf!("scan.belongs_installed_tool_hidden_folder", note = h.note)
            } else {
                h.note.to_string()
            };
            (it, vec![])
        });
        e.0.paths.push(h.path);
        e.0.markers.push(h.marker);
        e.0.files += h.agg.files;
        e.0.newest = fsx::max_time(e.0.newest, h.agg.newest);
        e.1.push(h.agg);
    }
    for (_, (mut it, parts)) in groups {
        set_freed(&mut it, &parts);
        let n = parts.len();
        if n > 1 {
            it.title = format!("{} ×{}", it.title, n);
        }
        sh.push(it);
    }
}

// ---------------------------------------------------------------- tool caches

enum Base {
    Home,
    Local,
    Cache,
}

fn base<'a>(ctx: &'a Ctx, b: &Base) -> &'a Path {
    match b {
        Base::Home => &ctx.home,
        Base::Local => &ctx.local,
        Base::Cache => &ctx.cache,
    }
}

/// Picks the Windows, Linux or macOS location of a folder.
fn os(win: (Base, &'static str), linux: (Base, &'static str), mac: (Base, &'static str)) -> (Base, &'static str) {
    if cfg!(windows) {
        win
    } else if cfg!(target_os = "macos") {
        mac
    } else {
        linux
    }
}

/// (base, folder, label, how it comes back)
fn tools() -> Vec<(Base, &'static str, &'static str, &'static str)> {
    use Base::*;
    let v = vec![
        (os((Local, "npm-cache"), (Home, ".npm"), (Home, ".npm")), t!("scan.npm_cache"), t!("scan.downloaded_again_npm_install")),
        (os((Local, "pnpm/store"), (Local, "pnpm/store"), (Home, "Library/pnpm/store")), t!("scan.pnpm_store"), t!("scan.downloaded_again_pnpm_install")),
        (os((Local, "pnpm-cache"), (Cache, "pnpm"), (Cache, "pnpm")), t!("scan.pnpm_cache"), t!("scan.downloaded_again_when_needed")),
        (os((Local, "Yarn/Cache"), (Cache, "yarn"), (Cache, "Yarn")), t!("scan.yarn_cache"), t!("scan.downloaded_again_yarn_install")),
        (os((Home, ".bun/install/cache"), (Home, ".bun/install/cache"), (Home, ".bun/install/cache")), t!("scan.bun_cache"), t!("scan.downloaded_again_bun_install")),
        (os((Local, "pip/cache"), (Cache, "pip"), (Cache, "pip")), t!("scan.pip_cache"), t!("scan.downloaded_again_pip_install")),
        (os((Local, "uv/cache"), (Cache, "uv"), (Home, ".cache/uv")), t!("scan.uv_cache"), t!("scan.downloaded_again_uv_sync_uv")),
        (os((Home, ".cargo/registry/cache"), (Home, ".cargo/registry/cache"), (Home, ".cargo/registry/cache")), t!("scan.cargo_registry_crate"), t!("scan.downloaded_again_cargo_build")),
        (os((Home, ".cargo/registry/src"), (Home, ".cargo/registry/src"), (Home, ".cargo/registry/src")), t!("scan.cargo_registry_unpacked"), t!("scan.unpacked_again_cargo_build")),
        (os((Home, ".cargo/git/checkouts"), (Home, ".cargo/git/checkouts"), (Home, ".cargo/git/checkouts")), t!("scan.cargo_git_checkouts"), t!("scan.downloaded_again_cargo_build")),
        (os((Home, ".nuget/packages"), (Home, ".nuget/packages"), (Home, ".nuget/packages")), t!("scan.nuget_packages"), t!("scan.downloaded_again_dotnet_restore_opening")),
        (os((Local, "NuGet/v3-cache"), (Local, "NuGet/v3-cache"), (Local, "NuGet/v3-cache")), t!("scan.nuget_http_cache"), t!("scan.downloaded_again_when_needed")),
        (os((Home, ".gradle/caches"), (Home, ".gradle/caches"), (Home, ".gradle/caches")), t!("scan.gradle_caches"), t!("scan.downloaded_again_gradle_build")),
        (os((Home, ".m2/repository"), (Home, ".m2/repository"), (Home, ".m2/repository")), t!("scan.maven_repository"), t!("scan.downloaded_again_maven_build")),
        (os((Local, "go-build"), (Cache, "go-build"), (Cache, "go-build")), t!("scan.go_build_cache"), t!("scan.rebuilt_when_needed")),
        (os((Home, "go/pkg/mod"), (Home, "go/pkg/mod"), (Home, "go/pkg/mod")), t!("scan.go_module_cache"), t!("scan.downloaded_again_go_build")),
        (os((Local, "ms-playwright"), (Cache, "ms-playwright"), (Cache, "ms-playwright")), t!("scan.playwright_browsers"), t!("scan.reinstall_npx_playwright_install")),
        (os((Home, ".cache/puppeteer"), (Home, ".cache/puppeteer"), (Home, ".cache/puppeteer")), t!("scan.puppeteer_browsers"), t!("scan.downloaded_again_npm_install_puppeteer")),
        (os((Home, ".cache/torch"), (Home, ".cache/torch"), (Home, ".cache/torch")), t!("scan.pytorch_hub_cache"), t!("scan.downloaded_again_when_model_used")),
        (os((Local, "electron/Cache"), (Cache, "electron"), (Cache, "electron")), t!("scan.electron_downloads"), t!("scan.downloaded_again_when_electron_app")),
        (os((Local, "electron-builder/Cache"), (Cache, "electron-builder"), (Cache, "electron-builder")), t!("scan.electron_builder_cache"), t!("scan.downloaded_again_build")),
        (os((Local, "node-gyp/Cache"), (Cache, "node-gyp"), (Cache, "node-gyp")), t!("scan.node_gyp_headers"), t!("scan.downloaded_again_when_native_module")),
        (os((Local, "deno"), (Cache, "deno"), (Cache, "deno")), t!("scan.deno_cache"), t!("scan.downloaded_again_when_deno_runs")),
        (os((Local, "Microsoft/vscode-cpptools/ipch"), (Cache, "vscode-cpptools/ipch"), (Cache, "vscode-cpptools/ipch")), t!("scan.c_intellisense_cache"), t!("scan.vs_code_recreates")),
    ];
    v.into_iter().map(|((b, sub), label, note)| (b, sub, label, note)).collect()
}

fn scan_tools(ctx: &Ctx, sh: &Shared) {
    let ctr = &sh.files[Cat::Tools as usize];
    let found: Vec<Item> = tools()
        .par_iter()
        .filter_map(|(b, sub, label, note)| {
            let p = join(base(ctx, b), sub);
            if !p.is_dir() {
                return None;
            }
            let a = dir_size_linked(&p, ctr);
            if a.bytes == 0 {
                return None;
            }
            let mut it = Item::new(Cat::Tools, *label, Action::Delete);
            it.detail = rel(ctx, &p);
            it.note = note.to_string();
            fill(&mut it, vec![(p, a.clone())]);
            set_freed(&mut it, &[a]);
            Some(it)
        })
        .collect();
    found.into_iter().for_each(|i| sh.push(i));
}

/// Sizes become what deleting really frees; the difference is explained in the note. Files shared
/// between two items count in neither, so a total is never more than what comes free.
fn set_freed(it: &mut Item, parts: &[Agg]) {
    it.sizes = fsx::freed_in_order(parts);
    it.bytes = it.sizes.iter().sum();
    let shared = parts.iter().map(|a| a.bytes).sum::<u64>() - it.bytes;
    if shared >= 1 << 20 {
        it.note = tf!("scan.shared_by_hard_links", note = it.note, size = fsx::human(shared));
    }
}

fn fill(it: &mut Item, parts: Vec<(PathBuf, Agg)>) {
    for (p, a) in parts {
        it.paths.push(p);
        it.sizes.push(a.bytes);
        it.markers.push(Marker::None);
        it.bytes += a.bytes;
        it.files += a.files;
        it.newest = fsx::max_time(it.newest, a.newest);
    }
}

// ---------------------------------------------------------------- AI tool caches

/// Electron/Chromium cache folders that apps rebuild by themselves.
const ELECTRON_CACHE: &[&str] = &[
    "Cache", "Code Cache", "GPUCache", "DawnCache", "DawnGraphiteCache", "DawnWebGPUCache", "CachedData",
    "CachedExtensionVSIXs", "CachedProfilesData", "logs", "Crashpad",
];
const ELECTRON_APPS: &[(&str, &str)] = &[
    ("Claude Desktop", "Claude"),
    ("VS Code", "Code"),
    ("VS Code Insiders", "Code - Insiders"),
    ("Cursor", "Cursor"),
    ("Windsurf", "Windsurf"),
    ("Kiro", "Kiro"),
    ("Trae", "Trae"),
];

fn scan_ai(ctx: &Ctx, sh: &Shared) {
    let ctr = &sh.files[Cat::Ai as usize];
    for (label, dir) in ELECTRON_APPS {
        let root = ctx.roaming.join(dir);
        if !root.is_dir() {
            continue;
        }
        let parts: Vec<(PathBuf, Agg)> = ELECTRON_CACHE
            .par_iter()
            .map(|c| root.join(c))
            .filter(|p| p.is_dir())
            .map(|p| {
                let a = dir_size(&p, ctr);
                (p, a)
            })
            .filter(|(_, a)| a.bytes > 0)
            .collect();
        if parts.is_empty() {
            continue;
        }
        let mut it = Item::new(Cat::Ai, format!("{label} — cache & log"), Action::Delete);
        it.detail = rel(ctx, &root);
        it.note = t!("scan.app_recreates_them_close_app").into();
        fill(&mut it, parts);
        sh.push(it);
    }

    // Claude Code / Codex / local model stores
    let claude = ctx.home.join(".claude");
    let codex = ctx.home.join(".codex");
    // (folder, title, action, note, only entries older than N days)
    let fixed: Vec<(PathBuf, String, Action, &str, Option<u64>)> = vec![
        (claude.join("debug"), t!("scan.claude_code_debug_logs").into(), Action::Delete, t!("scan.diagnostic_logs_not_needed_your"), None),
        (claude.join("shell-snapshots"), tf!("scan.claude_code_shell_snapshots_days", days = TEMP_DAYS), Action::Delete, t!("scan.shell_environment_snapshots_old_sessions"), Some(TEMP_DAYS)),
        (claude.join("todos"), t!("scan.claude_code_old_session_todos").into(), Action::Delete, t!("scan.task_lists_finished_sessions"), Some(30)),
        (claude.join("projects"), t!("scan.claude_code_conversation_history").into(), Action::Review, t!("scan.your_data_used_resume_search"), None),
        (claude.join("file-history"), t!("scan.claude_code_file_checkpoint_history").into(), Action::Review, t!("scan.used_undo_file_edits_view"), None),
        (codex.join("log"), t!("scan.codex_logs").into(), Action::Delete, t!("scan.diagnostic_logs"), None),
        (codex.join("sessions"), t!("scan.codex_session_history").into(), Action::Review, t!("scan.your_data_view_only"), None),
    ];
    // Personal: old Claude Code conversations / checkpoints. View-only unless the user allows it (P).
    let mut convo = Item::new(Cat::Ai, t!("scan.claude_code_conversations_30_days"), Action::Trash);
    convo.personal = true;
    convo.detail = rel(ctx, &claude.join("projects"));
    convo.note = t!("scan.personal_data_these_sessions_can").into();
    if let Ok(rd) = fs::read_dir(claude.join("projects")) {
        let dirs: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
        let parts: Vec<(Vec<PathBuf>, Vec<u64>, Agg)> = dirs.par_iter().map(|d| older_children(d, 30, ctr)).collect();
        for (ps, ss, a) in parts {
            convo.paths.extend(ps);
            convo.sizes.extend(ss);
            convo.bytes += a.bytes;
            convo.files += a.files;
            convo.newest = fsx::max_time(convo.newest, a.newest);
        }
    }
    let mut hist = Item::new(Cat::Ai, t!("scan.claude_code_file_checkpoints_30"), Action::Trash);
    hist.personal = true;
    hist.detail = rel(ctx, &claude.join("file-history"));
    hist.note = t!("scan.personal_data_file_edits_old").into();
    let (ps, ss, a) = older_children(&claude.join("file-history"), 30, ctr);
    (hist.paths, hist.sizes, hist.bytes, hist.files, hist.newest) = (ps, ss, a.bytes, a.files, a.newest);
    for mut it in [convo, hist] {
        if it.bytes > 0 {
            it.markers = vec![Marker::None; it.paths.len()];
            sh.push(it);
        }
    }

    for (p, label, action, note, days) in fixed {
        if !p.is_dir() {
            continue;
        }
        let parts = match days {
            Some(d) => {
                let (paths, sizes, _) = older_children(&p, d, ctr);
                paths.into_iter().zip(sizes).map(|(p, s)| (p, Agg { bytes: s, files: 1, ..Default::default() })).collect()
            }
            None => vec![(p.clone(), dir_size(&p, ctr))],
        };
        let mut it = Item::new(Cat::Ai, label, action);
        it.detail = rel(ctx, &p);
        it.note = note.to_string();
        fill(&mut it, parts);
        if it.bytes > 0 {
            sh.push(it);
        }
    }

    // ---- Phase 2: AI model stores (per-model) ----

    use crate::platform::ai_tools::{HfRepo, LmStudioModel, OllamaModel};

    // Ollama models (asks the installed ollama, so never in test mode)
    if !ctx.test {
        for m in OllamaModel::list_all() {
            let mut it = Item::new(Cat::Ai, format!("Ollama — {}", m.name), Action::OllamaRm);
            it.detail = m.path.display().to_string();
            it.note = tf!("scan.ollama_rm_get_back_ollama", name = m.name);
            it.bytes = m.bytes;
            it.files = 1;
            it.sizes = vec![m.bytes];
            it.paths = vec![m.path];
            sh.push(it);
        }
    }

    // LM Studio models
    for m in LmStudioModel::list_all(&ctx.home) {
        let mut it = Item::new(Cat::Ai, format!("LM Studio — {}", m.name), Action::LmStudioRm);
        it.detail = rel(ctx, &m.path);
        it.note = t!("scan.removes_model_folder_close_lm").into();
        it.bytes = m.bytes;
        it.files = 1;
        it.sizes = vec![m.bytes];
        it.paths = vec![m.path];
        sh.push(it);
    }

    // HF hub: one item per cached repo
    for r in HfRepo::list_all(&HfRepo::cache_dir(&ctx.home, ctx.test)) {
        // HF_HOME may point anywhere (another drive); rebroom only deletes inside the user's folders
        let inside = [&ctx.home, &ctx.local, &ctx.roaming, &ctx.temp].iter().any(|b| r.path.starts_with(b));
        let mut it = Item::new(Cat::Ai, format!("HF hub — {}", r.name), if inside { Action::HfCacheRm } else { Action::Review });
        it.detail = rel(ctx, &r.path);
        let age = crate::fsx::age_days(r.last_access).map(|d| tf!("scan.last_used_downloaded_days_ago", d = d)).unwrap_or_default();
        it.note = if inside {
            tf!("scan.downloaded_again_when_model_used_2", age = age)
        } else {
            tf!("scan.outside_user_folders_hf_home", age = age)
        };
        it.bytes = r.bytes;
        it.files = r.files;
        it.newest = r.last_access;
        it.sizes = vec![r.bytes];
        it.paths = vec![r.path];
        sh.push(it);
    }
    // uv and npm caches are listed once, as folders, in the Tools tab.
}

// ---------------------------------------------------------------- temp & system

/// Chromium browsers: (name, profiles folder). Windows keeps the caches inside User Data
/// (under LOCALAPPDATA); Linux and macOS keep them in a separate tree under the cache dir.
#[cfg(windows)]
const BROWSERS: &[(&str, &str)] = &[
    ("Chrome", "Google/Chrome/User Data"),
    ("Edge", "Microsoft/Edge/User Data"),
    ("Brave", "BraveSoftware/Brave-Browser/User Data"),
    ("Cốc Cốc", "CocCoc/Browser/User Data"),
];
#[cfg(target_os = "macos")]
const BROWSERS: &[(&str, &str)] = &[
    ("Chrome", "Google/Chrome"),
    ("Edge", "Microsoft Edge"),
    ("Brave", "BraveSoftware/Brave-Browser"),
    ("Chromium", "Chromium"),
];
#[cfg(not(any(windows, target_os = "macos")))]
const BROWSERS: &[(&str, &str)] = &[
    ("Chrome", "google-chrome"),
    ("Edge", "microsoft-edge"),
    ("Brave", "BraveSoftware/Brave-Browser"),
    ("Chromium", "chromium"),
];

/// VS Code's process names (lowercase). Its update installer waits in %TEMP% until VS Code restarts.
const VSCODE_EXE: &[&str] = &["code.exe", "code - insiders.exe"];

/// `vscode-stable-user-x64`, `vscode-insider-system-arm64`...: VS Code's downloaded update.
fn is_vscode_update(name: &str) -> bool {
    let n = name.to_lowercase();
    (n.starts_with("vscode-stable-") || n.starts_with("vscode-insider-")) && (n.contains("-user-") || n.contains("-system-"))
}

fn scan_temp(ctx: &Ctx, sh: &Shared) {
    let ctr = &sh.files[Cat::Temp as usize];

    // %TEMP%: only entries untouched for TEMP_DAYS (running programs keep their fresh files)
    if ctx.temp.is_dir() {
        let (old, recent) = fsx::split_children(&ctx.temp, TEMP_DAYS, ctr);
        // VS Code's downloaded update gets its own item whatever its age
        let is_vscode = |p: &PathBuf| cfg!(windows) && p.file_name().map(|n| is_vscode_update(&n.to_string_lossy())).unwrap_or(false);
        let (vscode, old): (Vec<_>, Vec<_>) = old.into_iter().partition(|(p, _)| is_vscode(p));
        let (vscode2, recent): (Vec<_>, Vec<_>) = recent.into_iter().partition(|(p, _)| is_vscode(p));
        let vscode: Vec<(PathBuf, Agg)> = vscode.into_iter().chain(vscode2).filter(|(_, a)| a.bytes > 0).collect();
        if !vscode.is_empty() {
            let running = crate::procs::snapshot().processes().values().any(|p| VSCODE_EXE.contains(&p.name().to_string_lossy().to_lowercase().as_str()));
            let mut it = Item::new(Cat::Temp, t!("scan.vscode_update_cache"), Action::Delete);
            it.detail = vscode.iter().map(|(p, _)| rel(ctx, p)).collect::<Vec<_>>().join(", ");
            it.note = if running && !ctx.test { t!("scan.vscode_update_close_first") } else { t!("scan.vscode_update_note") }.into();
            fill(&mut it, vscode);
            it.markers = vec![Marker::AppClosed(VSCODE_EXE); it.paths.len()];
            sh.push(it);
        }
        // what changed recently is shown, never offered: it may belong to a program that is running
        let (rpaths, rsizes, ragg) = fsx::unzip(recent);
        if ragg.bytes > 0 {
            let mut order: Vec<usize> = (0..rpaths.len()).collect();
            order.sort_by_key(|i| std::cmp::Reverse(rsizes[*i]));
            let top: Vec<String> = order
                .iter()
                .take(3)
                .map(|i| {
                    // GUID-named folders are long: keep the start, which is enough to find them
                    let n = rpaths[*i].file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    let n = if n.chars().count() > 16 { format!("{}…", n.chars().take(12).collect::<String>()) } else { n };
                    format!("{n} {}", fsx::human(rsizes[*i]))
                })
                .collect();
            let mut it = Item::new(Cat::Temp, tf!("scan.temp_recent", days = TEMP_DAYS), Action::Review);
            it.detail = tf!("scan.temp_entries", path = rel(ctx, &ctx.temp), count = rpaths.len());
            it.note = tf!("scan.temp_recent_note", days = TEMP_DAYS, top = top.join(" · "));
            it.markers = vec![Marker::None; rpaths.len()];
            it.paths = rpaths;
            it.sizes = rsizes;
            it.bytes = ragg.bytes;
            it.files = ragg.files;
            it.newest = ragg.newest;
            sh.push(it);
        }
        let (paths, sizes, agg) = fsx::unzip(old);
        if agg.bytes > 0 {
            let action = if cfg!(windows) { Action::Delete } else { Action::Review };
            let label = if cfg!(windows) { tf!("scan.temp_files_days_temp", days = TEMP_DAYS) } else { tf!("scan.temp_files_days", days = TEMP_DAYS) };
            let mut it = Item::new(Cat::Temp, label, action);
            it.detail = tf!("scan.temp_entries", path = rel(ctx, &ctx.temp), count = paths.len());
            it.note = if cfg!(windows) {
                tf!("scan.only_entries_unchanged_days_files", days = TEMP_DAYS)
            } else {
                tf!("scan.temp_shared_view_only", days = TEMP_DAYS)
            };
            it.markers = vec![Marker::None; paths.len()];
            it.paths = paths;
            it.sizes = sizes;
            it.bytes = agg.bytes;
            it.files = agg.files;
            it.newest = agg.newest;
            sh.push(it);
        }
    }

    let win_only = [
        (t!("scan.app_crash_dumps"), "CrashDumps", t!("scan.old_crash_reports_apps")),
        (t!("scan.directx_shader_cache"), "D3DSCache", t!("scan.windows_recreates")),
        (t!("scan.nvidia_shader_cache"), "NVIDIA/DXCache", t!("scan.driver_recreates")),
    ];
    for (label, sub, note) in if cfg!(windows) { &win_only[..] } else { &[] } {
        let (label, note) = (*label, *note);
        let p = join(&ctx.local, sub);
        if p.is_dir() {
            let a = dir_size(&p, ctr);
            if a.bytes > 0 {
                let mut it = Item::new(Cat::Temp, label, Action::Delete);
                it.detail = rel(ctx, &p);
                it.note = note.into();
                fill(&mut it, vec![(p, a)]);
                sh.push(it);
            }
        }
    }

    for (name, sub) in BROWSERS {
        let ud = join(&ctx.cache, sub);
        let Ok(rd) = fs::read_dir(&ud) else { continue };
        let profiles: Vec<PathBuf> = rd
            .flatten()
            .filter(|e| {
                let n = e.file_name().to_string_lossy().to_string();
                n == "Default" || n.starts_with("Profile ") || n == "Guest Profile"
            })
            .map(|e| e.path())
            .collect();
        let parts: Vec<(PathBuf, Agg)> = profiles
            .iter()
            .flat_map(|pr| ["Cache", "Code Cache", "GPUCache"].map(|c| pr.join(c)))
            .filter(|p| p.is_dir())
            .collect::<Vec<_>>()
            .par_iter()
            .map(|p| (p.clone(), dir_size(p, ctr)))
            .filter(|(_, a)| a.bytes > 0)
            .collect();
        if parts.is_empty() {
            continue;
        }
        let mut it = Item::new(Cat::Temp, tf!("scan.browser_cache", name = name), Action::Delete);
        it.detail = tf!("scan.browser_profiles", path = rel(ctx, &ud), count = profiles.len());
        it.note = t!("scan.passwords_history_logins_stay_pages").into();
        fill(&mut it, parts);
        sh.push(it);
    }

    if ctx.test {
        return;
    }
    // Recycle Bin / Trash (cross-platform)
    let (rb, n) = fsx::recycle_bin_size();
    if rb > 0 {
        let mut it = Item::new(Cat::Temp, if paths::platform() == "windows" { t!("scan.recycle_bin") } else { t!("scan.trash") }, Action::EmptyBin);
        it.detail = tf!("scan.bin_items", n = n);
        it.note = t!("scan.once_emptied_can_not_restored").into();
        it.bytes = rb;
        it.files = n;
        sh.push(it);
    }
    // ---- Windows-only: system paths, WSL, Docker ----
    if paths::platform() == "windows" {
        let review: Vec<(PathBuf, &str, &str)> = vec![
            (PathBuf::from(r"C:\Windows\Temp"), "Windows\\Temp", t!("scan.needs_administrator_rights_clean")),
            (PathBuf::from(r"C:\Windows\SoftwareDistribution\Download"), t!("scan.windows_update_downloads"), t!("scan.needs_administrator")),
        ];
        for (p, label, note) in review {
            if p.is_dir() {
                let a = dir_size(&p, ctr);
                if a.bytes > 0 {
                    let mut it = Item::new(Cat::Temp, label, Action::Review);
                    it.detail = p.display().to_string();
                    it.note = note.into();
                    fill(&mut it, vec![(p, a)]);
                    sh.push(it);
                }
            }
        }
        if let Ok(rd) = fs::read_dir("C:\\") {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().to_lowercase();
                let note = match n.as_str() {
                    "pagefile.sys" => t!("scan.virtual_memory_resize_windows_virtual"),
                    "hiberfil.sys" => t!("scan.hibernation_turn_off_powercfg_h"),
                    "swapfile.sys" => t!("scan.managed_windows"),
                    _ => continue,
                };
                if let Ok(md) = e.metadata() {
                    let mut it = Item::new(Cat::Temp, e.file_name().to_string_lossy().to_string(), Action::Review);
                    it.detail = format!("C:\\{}", e.file_name().to_string_lossy());
                    it.note = note.into();
                    it.bytes = md.len();
                    it.files = 1;
                    sh.push(it);
                }
            }
        }
        // WSL distros
        let distros = wsl::list_distros();
        let running = wsl::running_distros();
        for d in &distros {
            let file_size = d.file_size;
            // Measuring starts a stopped distro (and whatever it runs, e.g. Docker): only
            // measure distros that are already running.
            let used = if running.iter().any(|r| r.eq_ignore_ascii_case(&d.name)) { d.used_space() } else { None };
            let reclaimable = used.map(|u| file_size.saturating_sub(u));
            let action = if reclaimable != Some(0) { Action::CompactVhdx } else { Action::Review };
            let mut it = Item::new(Cat::Temp, format!("WSL — {} ({})", d.name, compact::human_vhdx(file_size, used)), action);
            it.detail = rel(ctx, &d.vhdx);
            let steps = t!("scan.compact_fstrim_shut_down_wsl");
            it.note = match reclaimable {
                Some(0) => t!("scan.vhdx_already_optimized").into(),
                Some(r) => tf!("scan.can_reclaimed", size = crate::fsx::human(r), steps = steps),
                None => tf!("scan.distro_stopped_free_space_not", steps = steps),
            };
            // unknown reclaimable counts as 0 so totals never promise space that may not exist
            it.bytes = reclaimable.unwrap_or(0);
            it.files = 1;
            it.paths = vec![d.vhdx.clone()];
            sh.push(it);
        }
        // Docker VHDX
        for dv in &docker::DockerVhdx::find_all() {
            let mut it = Item::new(Cat::Temp, format!("Docker — {}", dv.name), Action::Review);
            it.detail = dv.path.display().to_string();
            it.note = tf!("scan.shrink_prune_compact_vhdx", size = crate::fsx::human(dv.file_size));
            it.bytes = dv.file_size;
            it.files = 1;
            it.paths = vec![dv.path.clone()];
            sh.push(it);
        }
        if ctx.test {
            return;
        }
        let docker_df = match docker::DockerDf::read() {
            Some(df) => df,
            None => return,
        };

        if docker_df.build_cache > 0 {
            let mut it = Item::new(Cat::Temp, "Docker — build cache", crate::model::Action::DockerPruneBuild);
            it.bytes = docker_df.build_cache;
            it.files = 0;
            it.note = t!("scan.docker_builder_prune_f_next").into();
            it.detail = "docker builder cache".into();
            sh.push(it);
        }
        let dangling = docker::DockerDf::dangling_image_bytes();
        if dangling > 0 {
            let mut it = Item::new(Cat::Temp, t!("scan.docker_dangling_images"), crate::model::Action::DockerPruneImages);
            it.bytes = dangling;
            it.files = 0;
            it.note = "docker image prune -f --filter dangling=true".into();
            it.detail = "dangling images".into();
            sh.push(it);
        }
        let stopped = docker::DockerDf::stopped_container_bytes();
        if stopped > 0 {
            let mut it = Item::new(Cat::Temp, t!("scan.docker_stopped_containers"), crate::model::Action::DockerPruneContainers);
            it.bytes = stopped;
            it.files = 0;
            it.note = t!("scan.docker_container_prune_f_volumes").into();
            it.detail = "exited containers".into();
            sh.push(it);
        }
    }
}
