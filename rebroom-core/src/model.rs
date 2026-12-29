// SPDX-License-Identifier: GPL-3.0-or-later
//! Shared data model between scanners, actions and the UI.

use crate::t;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize};
use std::sync::Mutex;
use std::time::{Instant, SystemTime};

pub const NCAT: usize = 7;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cat {
    Dev = 0,
    Tools = 1,
    Ai = 2,
    Temp = 3,
    Dupes = 4,
    Ram = 5,
    /// The whole disk, largest first: view only, scanned only when asked for (`disk_map`).
    Disk = 6,
}

impl Cat {
    pub const ALL: [Cat; NCAT] = [Cat::Dev, Cat::Tools, Cat::Ai, Cat::Temp, Cat::Dupes, Cat::Ram, Cat::Disk];
    /// Categories whose items free disk space. RAM is memory, and the whole-disk rows cover the
    /// same files again: neither may be added to a disk total.
    pub const FREES_DISK: [Cat; 5] = [Cat::Dev, Cat::Tools, Cat::Ai, Cat::Temp, Cat::Dupes];
    pub fn name(self) -> &'static str {
        match self {
            Cat::Dev => t!("model.dev_projects"),
            Cat::Tools => t!("model.tool_caches"),
            Cat::Ai => t!("model.ai_caches"),
            Cat::Temp => t!("model.temp_system"),
            Cat::Dupes => t!("model.duplicates"),
            Cat::Ram => t!("model.ram"),
            Cat::Disk => t!("model.whole_disk"),
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            Cat::Dev => t!("model.project_dependencies_build_output_reinstall"),
            Cat::Tools => t!("model.packages_downloaded_npm_pip_uv"),
            Cat::Ai => t!("model.caches_claude_vs_code_cursor"),
            Cat::Temp => t!("model.old_temp_files_browser_caches"),
            Cat::Dupes => t!("model.identical_files_oldest_copy_kept"),
            Cat::Ram => t!("model.memory_hungry_apps_forgotten_dev"),
            Cat::Disk => t!("model.whole_disk_hint"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Permanently delete (regenerable data only).
    Delete,
    /// Move to Recycle Bin (could be user data).
    Trash,
    /// Kill process tree(s).
    Kill,
    EmptyBin,
    WslShutdown,
    /// Prune Docker build cache.
    DockerPruneBuild,
    /// Prune Docker dangling images.
    DockerPruneImages,
    /// Prune Docker stopped containers.
    DockerPruneContainers,
    /// Compact a WSL VHDX file (fstrim + shutdown + Optimize-VHD).
    CompactVhdx,
    /// Remove an Ollama model (`ollama rm`).
    OllamaRm,
    /// Remove an LM Studio model.
    LmStudioRm,
    /// Remove a HuggingFace hub repo/cache.
    HfCacheRm,
    /// Shown for information only.
    Review,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::Delete => t!("model.delete"),
            Action::Trash => if cfg!(windows) { t!("model.recycle_bin") } else { t!("model.trash") },
            Action::Kill => t!("model.end_process"),
            Action::EmptyBin => t!("model.empty_bin"),
            Action::WslShutdown => t!("model.shut_down_wsl"),
            Action::DockerPruneBuild => t!("model.prune_build_cache"),
            Action::DockerPruneImages => t!("model.prune_dangling"),
            Action::DockerPruneContainers => t!("model.prune_stopped"),
            Action::CompactVhdx => t!("model.compact_vhdx"),
            Action::OllamaRm => t!("model.remove_ollama_model"),
            Action::LmStudioRm => t!("model.remove_lm_studio_model"),
            Action::HfCacheRm => t!("model.remove_hf_cache"),
            Action::Review => t!("model.view_only"),
        }
    }
    pub fn actionable(self) -> bool {
        self != Action::Review
    }
}

/// Re-checked right before deletion so a moved/renamed folder is never removed by mistake.
#[derive(Clone, Debug)]
pub enum Marker {
    None,
    /// One of these files must exist in the parent directory (e.g. package.json beside node_modules).
    Parent(&'static [&'static str]),
    /// Parent directory must contain a file with one of these extensions (e.g. .csproj beside bin/obj).
    ParentExt(&'static [&'static str]),
    /// File that must exist inside the directory itself (e.g. pyvenv.cfg).
    Inside(&'static str),
    /// None of these programs (process names, lowercase) may be running: the folder belongs to them.
    AppClosed(&'static [&'static str]),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Pending,
    Done(u64),
    Failed(String),
}

#[derive(Clone, Debug)]
pub struct Item {
    pub id: usize,
    pub cat: Cat,
    pub title: String,
    pub detail: String,
    pub note: String,
    pub paths: Vec<PathBuf>,
    pub sizes: Vec<u64>,
    pub markers: Vec<Marker>,
    pub bytes: u64,
    pub files: u64,
    pub newest: Option<SystemTime>,
    pub action: Action,
    pub pids: Vec<u32>,
    /// Process start times (same order as pids): a reused PID is never killed.
    pub starts: Vec<u64>,
    pub group: u64,
    pub keeper: bool,
    /// Inside an installed tool's hidden folder: never bulk-selected, warned about.
    pub caution: bool,
    /// Your own data (AI chat history...): view-only unless you allow it (key P).
    pub personal: bool,
    pub selected: bool,
    pub status: Status,
}

impl Item {
    pub fn new(cat: Cat, title: impl Into<String>, action: Action) -> Item {
        Item {
            id: 0,
            cat,
            title: title.into(),
            detail: String::new(),
            note: String::new(),
            paths: vec![],
            sizes: vec![],
            markers: vec![],
            bytes: 0,
            files: 0,
            newest: None,
            action,
            pids: vec![],
            starts: vec![],
            group: 0,
            keeper: false,
            caution: false,
            personal: false,
            selected: false,
            status: Status::Pending,
        }
    }

    /// Drive letter of an item that is not on the disk of `home` ("E:"): cleaning it does not help
    /// that disk. Always `None` where disks have no letters.
    pub fn other_drive(&self, home: &Path) -> Option<String> {
        let d = drive(self.paths.first()?)?;
        (Some(d) != drive(home)).then(|| format!("{d}:"))
    }

    /// Counted in "can be freed": an action that frees disk space, not a kept copy.
    pub fn frees_disk(&self) -> bool {
        Cat::FREES_DISK.contains(&self.cat) && self.action.actionable() && !self.keeper
    }

    /// Counted in "view only": disk space that is shown but not offered.
    pub fn view_only_disk(&self) -> bool {
        Cat::FREES_DISK.contains(&self.cat) && self.action == Action::Review
    }
}

fn drive(p: &Path) -> Option<char> {
    use std::path::{Component, Prefix};
    match p.components().next()? {
        Component::Prefix(x) => match x.kind() {
            Prefix::Disk(d) | Prefix::VerbatimDisk(d) => Some((d as char).to_ascii_uppercase()),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Default)]
pub struct Shared {
    pub items: Mutex<Vec<Item>>,
    pub files: [AtomicU64; NCAT],
    pub done: [AtomicBool; NCAT],
    pub phase: Mutex<[String; NCAT]>,
    pub started: Mutex<Option<Instant>>,
    pub elapsed_ms: AtomicU64,
    /// Scan cache result of the last finished scan: folders reused / folders read from disk.
    pub cache_hits: AtomicU64,
    pub cache_misses: AtomicU64,
    /// Scanner threads still running; the last one to finish wraps up the scan.
    pub scans_left: AtomicUsize,
    /// Set only after the last scanner saved the cache and stored the timing.
    pub complete: AtomicBool,
    /// The whole-disk walk was asked for since the last scan (it ends with `done[Cat::Disk]`).
    pub disk_started: AtomicBool,
    // deletion progress
    pub del_running: AtomicBool,
    pub del_total: AtomicUsize,
    pub del_done: AtomicUsize,
    pub del_current: Mutex<String>,
    pub del_results: Mutex<Vec<(usize, Status)>>,
    /// Items of the last clean that were done only in part, with what was left and why
    /// ("1 file(s) open in Google Chrome (PID 884)").
    pub del_kept: Mutex<Vec<(usize, String)>>,
    /// Number of login/session entries kept during the last clean.
    pub kept_logins: AtomicU64,
    // options — the zero value is the safe default
    /// false (default) = keep logins, sessions, saved passwords and browsing history.
    pub drop_logins: AtomicBool,
    /// false (default) = personal data (AI chat history...) is view-only.
    pub allow_personal: AtomicBool,
}

impl Shared {
    pub fn push(&self, mut it: Item) {
        let mut v = self.items.lock().unwrap();
        it.id = v.len();
        v.push(it);
    }
    pub fn set_phase(&self, c: Cat, s: impl Into<String>) {
        self.phase.lock().unwrap()[c as usize] = s.into();
    }
    /// True once every category finished AND the scan was wrapped up (cache saved, timing
    /// stored), so callers never read half-written results or exit mid-save.
    pub fn all_done(&self) -> bool {
        self.complete.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// Well-known locations; overridable with --home for tests on a synthetic tree.
#[derive(Clone)]
pub struct Ctx {
    pub home: PathBuf,
    /// XDG_DATA_HOME / AppData\Local / ~/Library/Application Support
    pub local: PathBuf,
    /// XDG_CONFIG_HOME / AppData\Roaming / ~/Library/Application Support
    pub roaming: PathBuf,
    /// XDG_CACHE_HOME / AppData\Local / ~/Library/Caches
    pub cache: PathBuf,
    /// System temp dir (cross-platform)
    pub temp: PathBuf,
    /// Log directory: data_dir/rebroom/
    pub logdir: PathBuf,
    /// True when --home was given: system-wide paths (C:\, Recycle Bin, processes) are skipped.
    pub test: bool,
}

impl Ctx {
    pub fn new(home_override: Option<PathBuf>) -> Ctx {
        let ctx = Ctx::locate(home_override);
        adopt_old_logdir(&ctx.logdir);
        ctx
    }

    fn locate(home_override: Option<PathBuf>) -> Ctx {
        let real_home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"));
        match home_override {
            // test trees use the platform's own layout, so the real lookup paths get exercised
            Some(h) if cfg!(windows) => Ctx {
                local: h.join("AppData").join("Local"),
                roaming: h.join("AppData").join("Roaming"),
                cache: h.join("AppData").join("Local"),
                temp: h.join("AppData").join("Local").join("Temp"),
                home: h,
                logdir: real_home.join(".local").join("share").join("rebroom"),
                test: true,
            },
            Some(h) if cfg!(target_os = "macos") => Ctx {
                local: h.join("Library").join("Application Support"),
                roaming: h.join("Library").join("Application Support"),
                cache: h.join("Library").join("Caches"),
                temp: h.join("tmp"),
                home: h,
                logdir: real_home.join(".local").join("share").join("rebroom"),
                test: true,
            },
            Some(h) => Ctx {
                local: h.join(".local").join("share"),
                roaming: h.join(".config"),
                cache: h.join(".cache"),
                temp: h.join("tmp"),
                home: h,
                logdir: real_home.join(".local").join("share").join("rebroom"),
                test: true,
            },
            None => {
                let home = real_home;
                let temp = std::env::temp_dir();
                // data_local_dir: %LOCALAPPDATA% on Windows (data_dir would be Roaming), XDG_DATA_HOME elsewhere
                let local = dirs::data_local_dir().unwrap_or_else(|| home.join(".local").join("share"));
                let roaming = dirs::config_dir().unwrap_or_else(|| home.join(".config"));
                // %LOCALAPPDATA% on Windows, XDG_CACHE_HOME on Linux, ~/Library/Caches on macOS
                let cache = dirs::cache_dir().unwrap_or_else(|| home.join(".cache"));
                let logdir = local.join("rebroom");
                Ctx { home, local, roaming, cache, temp, logdir, test: false }
            }
        }
    }
}

/// The program used to be called "diskmop", and "sweep" before that: move its log folder (log, scan
/// cache, undo journal) to the new name once. Only a folder holding this program's own files is
/// taken, never another program's folder of that name, and nothing is overwritten.
fn adopt_old_logdir(logdir: &std::path::Path) {
    if logdir.exists() {
        return;
    }
    for name in ["diskmop", "sweep"] {
        let old = logdir.with_file_name(name);
        if holds_our_files(&old, name) {
            let _ = std::fs::rename(&old, logdir);
            return;
        }
    }
}

fn holds_our_files(dir: &std::path::Path, name: &str) -> bool {
    let dated_log = format!("{name}-20");
    std::fs::read_dir(dir).is_ok_and(|rd| {
        rd.flatten().any(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            n == "undo.tsv" || n == "scan-cache.tsv" || (n.starts_with(&dated_log) && n.ends_with(".log"))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ram_and_the_whole_disk_rows_are_not_disk_totals() {
        for (cat, counted) in [(Cat::Temp, true), (Cat::Ram, false), (Cat::Disk, false)] {
            assert_eq!(Item::new(cat, "x", Action::Review).view_only_disk(), counted, "{cat:?}");
        }
        assert!(!Item::new(Cat::Ram, "x", Action::Kill).frees_disk());
        assert!(Item::new(Cat::Dev, "x", Action::Delete).frees_disk());
    }

    #[cfg(windows)]
    #[test]
    fn items_on_another_drive_are_recognised() {
        let on = |p: &str| {
            let mut it = Item::new(Cat::Temp, "x", Action::Delete);
            it.paths = vec![PathBuf::from(p)];
            it.other_drive(Path::new(r"C:\Users\me"))
        };
        assert_eq!(on(r"\\?\E:\WSL\ext4.vhdx").as_deref(), Some("E:"));
        assert_eq!(on(r"e:\models").as_deref(), Some("E:"));
        assert_eq!(on(r"c:\x"), None);
        assert_eq!(Item::new(Cat::Temp, "no path", Action::EmptyBin).other_drive(Path::new(r"C:\")), None);
    }

    #[test]
    fn data_saved_under_an_old_name_is_taken_over_once() {
        let root = std::env::temp_dir().join(format!("rebroom-adopt-test-{}", std::process::id()));
        let new = root.join("rebroom");
        let old = root.join("diskmop");
        std::fs::create_dir_all(&old).unwrap();

        // a folder of another program with the same name stays where it is
        std::fs::write(old.join("settings.json"), "x").unwrap();
        adopt_old_logdir(&new);
        assert!(old.exists() && !new.exists());

        // ours moves, and a later folder never replaces it
        std::fs::write(old.join("undo.tsv"), "first").unwrap();
        adopt_old_logdir(&new);
        assert!(!old.exists());
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("undo.tsv"), "second").unwrap();
        adopt_old_logdir(&new);
        assert_eq!(std::fs::read_to_string(new.join("undo.tsv")).unwrap(), "first");
        assert!(old.exists());

        std::fs::remove_dir_all(&root).unwrap();
    }
}
