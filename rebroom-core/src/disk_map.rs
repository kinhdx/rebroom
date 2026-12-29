// SPDX-License-Identifier: GPL-3.0-or-later
//! "Whole disk": what fills the disk that holds the user's profile, largest first.
//!
//! Read-only and separate from the normal scan, because it walks every folder: it only runs when
//! asked for. The rows never overlap and add up to the used space of the disk; what could not be
//! read is a row of its own, so the answer never looks more complete than it is.

use crate::fsx::{self, human};
use crate::model::{Action, Cat, Ctx, Item, Shared};
use crate::{t, tf};
use rayon::prelude::*;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// A folder or a large file. `kids` holds only the parts worth a row of their own.
struct Node {
    path: PathBuf,
    bytes: u64,
    files: u64,
    is_file: bool,
    kids: Vec<Node>,
}

struct Walk<'a> {
    /// Parts smaller than this are only counted in their parent.
    keep: u64,
    /// Files with several names (hard links) already counted once.
    seen: Mutex<HashSet<u64>>,
    denied: Mutex<Vec<PathBuf>>,
    ctr: &'a AtomicU64,
    /// Not walked in the first pass (see `walk_disk`).
    later: Option<PathBuf>,
    windows_dir: PathBuf,
    #[cfg(unix)]
    dev: u64,
}

impl Walk<'_> {
    /// Space a file takes on the disk; 0 for one that was already counted under another name.
    fn on_disk(&self, p: &Path, md: &fs::Metadata, in_windows: bool) -> u64 {
        let bytes = fsx::allocated(p, md);
        // Windows' own folders are full of small hard links; elsewhere only larger files matter,
        // and asking for the link count of every file would take minutes
        if bytes >= fsx::LINK_MIN || (in_windows && bytes > 0) {
            if let Some((id, count)) = fsx::links_of(p, md) {
                if count > 1 && !self.seen.lock().unwrap().insert(id) {
                    return 0;
                }
            }
        }
        bytes
    }

    fn walk(&self, dir: &Path) -> Node {
        let mut node = Node { path: dir.to_path_buf(), bytes: 0, files: 0, is_file: false, kids: vec![] };
        let rd = match fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(_) => {
                self.denied.lock().unwrap().push(dir.to_path_buf());
                return node;
            }
        };
        let in_windows = cfg!(windows) && dir.starts_with(&self.windows_dir);
        let mut subs = vec![];
        for e in rd.flatten() {
            let Ok(md) = e.metadata() else { continue };
            if fsx::is_link_or_remote(&md) {
                continue;
            }
            let p = e.path();
            if md.is_dir() {
                #[cfg(unix)]
                if std::os::unix::fs::MetadataExt::dev(&md) != self.dev {
                    continue; // another disk mounted here
                }
                if self.later.as_deref() != Some(&p) {
                    subs.push(p);
                }
                continue;
            }
            let bytes = self.on_disk(&p, &md, in_windows);
            node.bytes += bytes;
            node.files += 1;
            if bytes > 0 && bytes >= self.keep {
                node.kids.push(Node { path: p, bytes, files: 1, is_file: true, kids: vec![] });
            }
        }
        self.ctr.fetch_add(node.files, Ordering::Relaxed);
        let found: Vec<Node> = subs.par_iter().map(|d| self.walk(d)).collect();
        for k in found {
            node.add(k, self.keep);
        }
        node
    }
}

impl Node {
    fn add(&mut self, k: Node, keep: u64) {
        self.bytes += k.bytes;
        self.files += k.files;
        if k.bytes > 0 && k.bytes >= keep {
            self.kids.push(k);
        }
    }
}

/// One row: a place on the disk, or what is left of a folder after its large parts got their own.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub path: PathBuf,
    pub bytes: u64,
    pub files: u64,
    pub rest: bool,
    /// Largest parts of a "rest" row, which have no row of their own.
    pub parts: Vec<(String, u64)>,
}

/// Folders that only hold other things: their parts are shown instead.
fn is_container(p: &Path, root: &Path, home: &Path) -> bool {
    let users = home.parent().unwrap_or(root);
    if p == root || p == users || p.parent() == Some(users) {
        return true;
    }
    let name = p.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if p.parent() == Some(root) {
        return ["windows", "program files", "program files (x86)", "programdata", "usr", "var", "opt", "home", "library", "applications"].contains(&name.as_str());
    }
    let app_data = home.join("AppData");
    p == app_data || p.parent() == Some(&app_data)
}

/// Splits the tree into rows. Large folders of the user are opened further, because "Documents,
/// 40 GB" does not say what to do.
fn split(n: Node, root: &Path, home: &Path, min: u64, big: u64, out: &mut Vec<Place>) {
    let (large, mut small): (Vec<Node>, Vec<Node>) = n.kids.into_iter().partition(|k| k.bytes >= min);
    let inside: u64 = large.iter().map(|k| k.bytes).sum();
    // a folder of many small parts, or of large files only, says more by its own name
    let worth_opening = n.bytes >= big && n.path.starts_with(home) && inside * 2 >= n.bytes && large.iter().any(|k| !k.is_file);
    if large.is_empty() || !(is_container(&n.path, root, home) || worth_opening) {
        out.push(Place { path: n.path, bytes: n.bytes, files: n.files, rest: false, parts: vec![] });
        return;
    }
    let files_inside: u64 = large.iter().map(|k| k.files).sum();
    if n.bytes > inside {
        small.sort_by_key(|k| std::cmp::Reverse(k.bytes));
        let parts = small.iter().take(3).map(|k| (name_of(&k.path), k.bytes)).collect();
        out.push(Place { path: n.path, bytes: n.bytes - inside, files: n.files.saturating_sub(files_inside), rest: true, parts });
    }
    for k in large {
        split(k, root, home, min, big, out);
    }
}

fn name_of(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| p.display().to_string())
}

/// Folds rows too small to matter into the rest of the whole disk; the sum stays the same.
fn fold(places: Vec<Place>, root: &Path, min: u64) -> Vec<Place> {
    let (mut rows, small): (Vec<Place>, Vec<Place>) = places.into_iter().partition(|p| p.bytes >= min && !(p.rest && p.path == root));
    let (bytes, files) = small.iter().fold((0, 0), |(b, f), p| (b + p.bytes, f + p.files));
    if bytes > 0 {
        rows.push(Place { path: root.to_path_buf(), bytes, files, rest: true, parts: vec![] });
    }
    rows.sort_by_key(|p| std::cmp::Reverse(p.bytes));
    rows
}

/// Top folder of the disk that holds the profile; a test tree is its own disk.
fn root_of(ctx: &Ctx) -> PathBuf {
    if ctx.test {
        return ctx.home.clone();
    }
    ctx.home.ancestors().last().unwrap_or(&ctx.home).to_path_buf()
}

fn walk_disk(root: &Path, keep: u64, ctr: &AtomicU64) -> (Node, Vec<PathBuf>) {
    let windows_dir = root.join("Windows");
    // WinSxS shares most of its files with the rest of Windows. It is walked last, so its row
    // shows what it alone takes, and the result does not depend on which thread came first.
    let later = Some(windows_dir.join("WinSxS")).filter(|p| cfg!(windows) && p.is_dir());
    let mut w = Walk {
        keep,
        seen: Mutex::new(HashSet::new()),
        denied: Mutex::new(vec![]),
        ctr,
        later: later.clone(),
        windows_dir: windows_dir.clone(),
        #[cfg(unix)]
        dev: fs::metadata(root).map(|m| std::os::unix::fs::MetadataExt::dev(&m)).unwrap_or(0),
    };
    let mut top = w.walk(root);
    if let Some(p) = later {
        w.later = None;
        let sxs = w.walk(&p);
        top.bytes += sxs.bytes;
        top.files += sxs.files;
        match top.kids.iter_mut().find(|k| k.path == windows_dir) {
            Some(win) => win.add(sxs, keep),
            None => top.kids.push(sxs),
        }
    }
    (top, w.denied.into_inner().unwrap())
}

/// Why a place is large and what can be done about it.
fn advice(p: &Place, ctx: &Ctx, root: &Path) -> &'static str {
    let name = p.path.file_name().map(|n| n.to_string_lossy().to_lowercase()).unwrap_or_default();
    if p.path == root {
        return t!("disk.note_small");
    }
    match name.as_str() {
        "pagefile.sys" => return t!("scan.virtual_memory_resize_windows_virtual"),
        "hiberfil.sys" => return t!("scan.hibernation_turn_off_powercfg_h"),
        "swapfile.sys" => return t!("scan.managed_windows"),
        "winsxs" => return t!("disk.note_winsxs"),
        "installer" if p.path.parent() == Some(&root.join("Windows")) => return t!("disk.note_installer"),
        _ => {}
    }
    if p.path.starts_with(&ctx.temp) {
        t!("disk.note_temp")
    } else if p.path.starts_with(root.join("Windows")) {
        t!("disk.note_windows")
    } else if ["Program Files", "Program Files (x86)"].iter().any(|d| p.path.starts_with(root.join(d))) {
        t!("disk.note_program")
    } else if [&ctx.local, &ctx.roaming, &ctx.home.join("AppData"), &root.join("ProgramData")].iter().any(|d| p.path.starts_with(d)) {
        t!("disk.note_app_data")
    } else if p.path.strip_prefix(&ctx.home).ok().and_then(|r| r.components().next()).is_some_and(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
        t!("disk.note_tool")
    } else if p.path.starts_with(&ctx.home) {
        t!("disk.note_yours")
    } else {
        t!("disk.note_other")
    }
}

/// Walks the disk and pushes the rows as view-only items of `Cat::Disk`.
pub fn scan(ctx: &Ctx, sh: &Shared) {
    let root = root_of(ctx);
    let used = if ctx.test {
        0
    } else {
        let (free, total) = fsx::disk_free(&root);
        total.saturating_sub(free)
    };
    let (top, mut denied) = walk_disk(&root, used / 2000, &sh.files[Cat::Disk as usize]);
    let measured = top.bytes;
    let whole = used.max(measured);
    let min = whole / 200;
    let mut places = vec![];
    split(top, &root, &ctx.home, min, whole / 20, &mut places);
    let mut items: Vec<Item> = fold(places, &root, min)
        .into_iter()
        .map(|p| {
            let name = name_of(&p.path);
            let title = match (p.path == root, p.rest) {
                (true, _) => t!("disk.small").to_string(),
                (_, true) => tf!("disk.rest_of", name = name),
                _ => name,
            };
            let mut it = Item::new(Cat::Disk, title, Action::Review);
            it.detail = crate::scan::rel(ctx, &p.path);
            it.note = if p.parts.is_empty() {
                advice(&p, ctx, &root).into()
            } else {
                tf!("disk.note_rest", list = p.parts.iter().map(|(n, b)| format!("{n} {}", human(*b))).collect::<Vec<_>>().join(" · "))
            };
            it.bytes = p.bytes;
            it.files = p.files;
            it
        })
        .collect();
    // a small difference is normal (the disk changes during the scan), a large one is a finding
    let unread = used.saturating_sub(measured);
    if unread > 0 && (unread >= min || !denied.is_empty()) {
        denied.sort_by_key(|p| (p.components().count(), p.clone()));
        let names: Vec<String> = denied.iter().take(3).map(|p| p.display().to_string()).collect();
        let mut it = Item::new(Cat::Disk, t!("disk.unread"), Action::Review);
        it.detail = tf!("disk.unread_folders", n = denied.len());
        it.note = tf!("disk.unread_note", list = names.join(" · "));
        it.bytes = unread;
        items.push(it);
    }
    items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
    fsx::log_line(&ctx.logdir, &format!("DISK {} used {}, read {}, {} folders not readable", root.display(), human(used), human(measured), denied.len()));
    items.into_iter().for_each(|i| sh.push(i));
}

/// Starts the walk in the background, once per scan.
pub fn start(ctx: Arc<Ctx>, sh: Arc<Shared>) {
    if sh.disk_started.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(move || {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan(&ctx, &sh))).is_err() {
            fsx::log_line(&ctx.logdir, "ERROR whole-disk scan panicked; its result is incomplete");
        }
        sh.done[Cat::Disk as usize].store(true, Ordering::Release);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(p: &Path, kb: usize) {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, vec![b'x'; kb * 1024]).unwrap();
    }

    #[test]
    fn rows_add_up_and_a_hard_link_counts_once() {
        let base = std::env::temp_dir().join(format!("rebroom-disk-test-{}", std::process::id()));
        let home = base.join("fakehome");
        file(&home.join("AppData").join("Roaming").join("ChatApp").join("media.db"), 4000);
        file(&home.join("AppData").join("Local").join("Other").join("b.bin"), 1000);
        file(&home.join("Documents").join("film").join("a.mp4"), 3000);
        file(&home.join("tiny.txt"), 4);
        fs::hard_link(home.join("Documents").join("film").join("a.mp4"), home.join("Documents").join("film").join("same.mp4")).unwrap();

        let ctx = Ctx::new(Some(home.clone()));
        let sh = Shared::default();
        scan(&ctx, &sh);
        let items = sh.items.lock().unwrap().clone();
        fs::remove_dir_all(&base).unwrap();

        assert_eq!(items.iter().map(|i| i.bytes).sum::<u64>(), 8004 * 1024, "{:?}", items.iter().map(|i| (&i.title, i.bytes)).collect::<Vec<_>>());
        assert!(items.iter().all(|i| i.cat == Cat::Disk && !i.action.actionable()), "never offered for cleaning");
        assert!(items.windows(2).all(|w| w[0].bytes >= w[1].bytes), "largest first");
        if cfg!(windows) {
            assert_eq!(items[0].title, "ChatApp", "AppData is opened, not shown as one row");
        }
    }

    #[test]
    fn small_parts_are_folded_without_losing_bytes() {
        let root = Path::new("root");
        let p = |n: &str, bytes| Place { path: root.join(n), bytes, files: 1, rest: false, parts: vec![] };
        let rows = fold(vec![p("a", 50), p("b", 3), p("c", 70), p("d", 2)], root, 10);
        assert_eq!(rows.iter().map(|r| r.bytes).collect::<Vec<_>>(), [70, 50, 5]);
        assert!(rows[2].rest && rows[2].path == root);
    }
}
