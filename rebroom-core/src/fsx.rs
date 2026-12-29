// SPDX-License-Identifier: GPL-3.0-or-later
//! File-system helpers: fast parallel sizing, safe deletion, Recycle Bin / Trash and disk info.

use rayon::prelude::*;
#[cfg(windows)]
use std::ffi::OsStr;
use std::fs;
use std::io::Write;
#[cfg(windows)]
use std::os::windows::ffi::OsStrExt;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::scan_cache::{self, Session};

#[cfg(windows)]
const ATTR_READONLY: u32 = 0x1;
#[cfg(any(windows, test))]
const ATTR_REPARSE: u32 = 0x400;

/// Total size / file count / newest modification time of a tree.
#[derive(Default, Clone)]
pub struct Agg {
    pub bytes: u64,
    pub files: u64,
    pub newest: Option<SystemTime>,
    /// Files with more than one name; only filled by `dir_size_linked`.
    pub links: Vec<Link>,
}

/// One name of a file that has several (hard links, as uv and pnpm make between their cache and
/// the projects). Its space is freed only when the last name goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Link {
    /// File number, unique on its volume.
    pub id: u64,
    /// How many names the file has in total.
    pub count: u32,
    pub bytes: u64,
}

/// Bytes each folder really frees when they are deleted in this order. A file with several names
/// counts where its last name goes, and nowhere while a name outside these folders is left.
pub fn freed_in_order(parts: &[Agg]) -> Vec<u64> {
    let mut gone: std::collections::HashMap<u64, u32> = Default::default();
    parts
        .iter()
        .map(|a| {
            let mut freed = a.bytes;
            for l in &a.links {
                freed = freed.saturating_sub(l.bytes);
                let n = gone.entry(l.id).or_default();
                *n += 1;
                if *n == l.count {
                    freed += l.bytes;
                }
            }
            freed
        })
        .collect()
}

impl Agg {
    pub fn merge(mut self, o: Agg) -> Agg {
        self.bytes += o.bytes;
        self.files += o.files;
        self.newest = max_time(self.newest, o.newest);
        self.links.extend(o.links);
        self
    }
}

pub fn max_time(a: Option<SystemTime>, b: Option<SystemTime>) -> Option<SystemTime> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

/// Junctions, symlinks and cloud placeholders are never followed or counted.
/// Last time a file was created OR modified: files extracted from archives keep old mtimes,
/// so mtime alone would make a fresh installer folder look old.
pub fn touched(md: &fs::Metadata) -> Option<SystemTime> {
    max_time(md.modified().ok(), md.created().ok())
}

/// Windows: junction, symlink or cloud placeholder. Elsewhere: symlink (the metadata must come
/// from `symlink_metadata` or `DirEntry::metadata`, which do not follow links).
pub fn is_reparse(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        md.file_attributes() & ATTR_REPARSE != 0
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}

/// OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS: the content is not on this disk.
#[cfg(any(windows, test))]
const ATTR_CLOUD_ONLY: u32 = 0x1000 | 0x4_0000 | 0x40_0000;

#[cfg(any(windows, test))]
fn cloud_only_bits(attrs: u32) -> bool {
    attrs & ATTR_CLOUD_ONLY != 0
}

/// Windows: a file whose content lives only at a sync provider (OneDrive "online-only" and the
/// like). Reading it would download it, so nothing may open such a file just to look at it.
/// Elsewhere: never.
pub fn is_cloud_only(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        cloud_only_bits(md.file_attributes())
    }
    #[cfg(not(windows))]
    {
        let _ = md;
        false
    }
}

/// Windows: a file or folder of a sync program (OneDrive and the like) whose content IS on this
/// disk. Such an entry is a reparse point, but not a link: it does not lead anywhere else, so it
/// can be read and removed like an ordinary one. Elsewhere: never.
pub fn is_synced_local(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        // `is_symlink` is true for every reparse point that stands for another path
        // (symlink, junction); the sync programs' tags are not of that kind.
        synced_local_bits(md.file_attributes(), md.file_type().is_symlink())
    }
    #[cfg(not(windows))]
    {
        let _ = md;
        false
    }
}

#[cfg(any(windows, test))]
fn synced_local_bits(attrs: u32, is_link: bool) -> bool {
    attrs & ATTR_REPARSE != 0 && !is_link && !cloud_only_bits(attrs)
}

/// A link or a file that is not on this disk: never read through it and never remove it.
pub fn is_link_or_remote(md: &fs::Metadata) -> bool {
    is_cloud_only(md) || (is_reparse(md) && !is_synced_local(md))
}

#[cfg(test)]
mod link_tests {
    use super::*;

    #[test]
    fn shared_files_count_only_where_the_last_name_goes() {
        let l = |id, count| Link { id, count, bytes: 10 };
        let a = |bytes, links| Agg { bytes, links, ..Default::default() };
        assert_eq!(freed_in_order(&[a(100, vec![])]), [100]);
        assert_eq!(freed_in_order(&[a(100, vec![l(1, 2)])]), [90], "the other name is elsewhere");
        assert_eq!(freed_in_order(&[a(100, vec![l(1, 2), l(1, 2)])]), [90], "two names inside: the file counts once");
        assert_eq!(freed_in_order(&[a(100, vec![l(1, 2)]), a(50, vec![l(1, 2)])]), [90, 50]);
    }

    #[test]
    fn a_cache_linked_into_a_project_frees_only_its_own_files() {
        let root = std::env::temp_dir().join(format!("rebroom-link-test-{}", std::process::id()));
        let (cache, venv) = (root.join("cache"), root.join("venv"));
        fs::create_dir_all(&cache).unwrap();
        fs::create_dir_all(&venv).unwrap();
        fs::write(cache.join("shared.bin"), vec![1; 200_000]).unwrap();
        fs::write(cache.join("own.bin"), vec![1; 100_000]).unwrap();
        fs::hard_link(cache.join("shared.bin"), venv.join("shared.bin")).unwrap();
        let ctr = AtomicU64::new(0);
        let (c, v) = (size_live(&cache, &ctr, true), size_live(&venv, &ctr, true));
        assert_eq!((c.bytes, freed_in_order(&[c.clone()])), (300_000, vec![100_000]));
        assert_eq!(freed_in_order(&[c, v]), [100_000, 200_000]);
        fs::remove_dir_all(&root).unwrap();
    }
}

#[cfg(test)]
mod cloud_tests {
    use super::{cloud_only_bits, synced_local_bits};

    #[test]
    fn synced_files_on_this_disk_are_not_links() {
        assert!(synced_local_bits(0x0018_0420, false), "synced file, on this disk");
        assert!(synced_local_bits(0x0000_0410, false), "synced folder, on this disk");
        assert!(!synced_local_bits(0x0050_1620, false), "online-only");
        assert!(!synced_local_bits(0x0000_0410, true), "junction or symlink");
        assert!(!synced_local_bits(0x0000_0020, false), "ordinary file: not a reparse point at all");
    }

    #[test]
    fn online_only_files_are_recognised_by_their_attributes() {
        assert!(cloud_only_bits(0x0050_1620), "online-only, with the reparse bit");
        assert!(cloud_only_bits(0x0040_0020), "online-only, reparse bit hidden from the process");
        assert!(!cloud_only_bits(0x0018_0420), "synced and on this disk");
        assert!(!cloud_only_bits(0x0000_0020), "ordinary file");
    }
}

fn is_readonly(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        md.file_attributes() & ATTR_READONLY != 0
    }
    #[cfg(not(windows))]
    {
        md.permissions().readonly()
    }
}

/// Smaller files are not asked for their link count: every question opens the file, and small
/// files hardly change the total. They count as if they had one name.
pub const LINK_MIN: u64 = 16 * 1024;

/// (file number, number of names) of a file. Opens it for its attributes only: the content is not
/// read and an online-only file is not downloaded.
#[cfg(windows)]
pub fn links_of(p: &Path, _md: &fs::Metadata) -> Option<(u64, u32)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES};
    let f = fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(p).ok()?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) } == 0 {
        return None;
    }
    Some((((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64, info.nNumberOfLinks))
}

#[cfg(not(windows))]
pub fn links_of(_p: &Path, md: &fs::Metadata) -> Option<(u64, u32)> {
    use std::os::unix::fs::MetadataExt;
    Some((md.ino(), md.nlink() as u32))
}

/// Space a file takes on the disk: compressed and sparse files take less than their length.
#[cfg(windows)]
pub fn allocated(p: &Path, md: &fs::Metadata) -> u64 {
    use windows_sys::Win32::Storage::FileSystem::{GetCompressedFileSizeW, INVALID_FILE_SIZE};
    const SPARSE_OR_COMPRESSED: u32 = 0x200 | 0x800;
    if md.file_attributes() & SPARSE_OR_COMPRESSED != 0 {
        let mut high = 0u32;
        let low = unsafe { GetCompressedFileSizeW(wide(p.as_os_str()).as_ptr(), &mut high) };
        if low != INVALID_FILE_SIZE {
            return ((high as u64) << 32) | low as u64;
        }
    }
    md.len().div_ceil(4096) * 4096
}

#[cfg(not(windows))]
pub fn allocated(_p: &Path, md: &fs::Metadata) -> u64 {
    std::os::unix::fs::MetadataExt::blocks(md) * 512
}

/// One directory level: aggregate of its direct files + its (non-reparse) subdirectories.
/// On Windows `DirEntry::metadata` comes from the directory listing itself (no extra syscall).
/// `links` also collects the files that have several names.
fn read_level(p: &Path, links: bool) -> Option<(Agg, Vec<PathBuf>)> {
    let rd = fs::read_dir(p).ok()?;
    let mut agg = Agg::default();
    let mut subs = Vec::new();
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue };
        if is_reparse(&md) {
            continue;
        }
        if md.is_dir() {
            subs.push(e.path());
        } else {
            agg.bytes += md.len();
            agg.files += 1;
            agg.newest = max_time(agg.newest, touched(&md));
            if links && md.len() >= LINK_MIN {
                if let Some((id, count)) = links_of(&e.path(), &md).filter(|(_, n)| *n > 1) {
                    agg.links.push(Link { id, count, bytes: md.len() });
                }
            }
        }
    }
    Some((agg, subs))
}

/// Parallel recursive size. Reuses the per-folder scan cache when a scan session is active;
/// see `scan_cache` for what can lag. Never follows junctions/symlinks/reparse points.
pub fn dir_size(p: &Path, ctr: &AtomicU64) -> Agg {
    sized(p, ctr, false)
}

/// `dir_size` that also collects hard links, for folders offered for deletion (`freed_in_order`).
pub fn dir_size_linked(p: &Path, ctr: &AtomicU64) -> Agg {
    sized(p, ctr, true)
}

fn sized(p: &Path, ctr: &AtomicU64, links: bool) -> Agg {
    match scan_cache::session() {
        Some(s) => dir_size_cached(p, ctr, &s, links),
        None => size_live(p, ctr, links),
    }
}

/// Recursive size read straight from disk (no cache). Used wherever age or post-delete
/// numbers drive a decision.
pub fn dir_size_live(p: &Path, ctr: &AtomicU64) -> Agg {
    size_live(p, ctr, false)
}

fn size_live(p: &Path, ctr: &AtomicU64, links: bool) -> Agg {
    let Some((agg, subs)) = read_level(p, links) else { return Agg::default() };
    ctr.fetch_add(agg.files, Ordering::Relaxed);
    let sub = subs.par_iter().map(|d| size_live(d, ctr, links)).reduce(Agg::default, |a, b| a.merge(b));
    agg.merge(sub)
}

fn dir_size_cached(p: &Path, ctr: &AtomicU64, s: &Session, links: bool) -> Agg {
    let key = p.to_str();
    let mtime = fs::symlink_metadata(p).ok().and_then(|m| m.modified().ok()).and_then(scan_cache::nanos);
    let level = match (key, mtime) {
        (Some(k), Some(mt)) => match s.lookup(k, mt, links) {
            Some(e) => {
                let subs = e.subdirs.iter().map(|n| p.join(n)).collect();
                Some((Agg { bytes: e.bytes, files: e.files, newest: scan_cache::from_nanos(e.newest), links: e.links.unwrap_or_default() }, subs))
            }
            None => read_level(p, links).inspect(|(a, subs)| {
                // names that are not valid Unicode cannot round-trip through the file: don't cache
                let names: Option<Vec<String>> = subs.iter().map(|d| d.file_name()?.to_str().map(str::to_string)).collect();
                if let Some(subdirs) = names {
                    let newest = a.newest.and_then(scan_cache::nanos).unwrap_or(0);
                    let read_at = scan_cache::nanos(SystemTime::now()).unwrap_or(0);
                    s.store(k, scan_cache::Entry { mtime: mt, read_at, bytes: a.bytes, files: a.files, newest, links: links.then(|| a.links.clone()), subdirs });
                }
            }),
        },
        _ => read_level(p, links),
    };
    let Some((agg, subs)) = level else { return Agg::default() };
    ctr.fetch_add(agg.files, Ordering::Relaxed);
    let sub = subs.par_iter().map(|d| dir_size_cached(d, ctr, s, links)).reduce(Agg::default, |a, b| a.merge(b));
    agg.merge(sub)
}

/// Size of a file or directory (not following reparse points). Always live: it feeds the
/// age filter in `older_children` and the "left after delete" re-measure.
pub fn path_size(p: &Path, ctr: &AtomicU64) -> Agg {
    match fs::symlink_metadata(p) {
        Ok(md) if is_reparse(&md) => Agg::default(),
        Ok(md) if md.is_dir() => dir_size_live(p, ctr),
        Ok(md) => Agg { bytes: md.len(), files: 1, newest: touched(&md), links: vec![] },
        Err(_) => Agg::default(),
    }
}

/// Direct children of `dir` whose newest content is older than `days`.
pub fn older_children(dir: &Path, days: u64, ctr: &AtomicU64) -> (Vec<PathBuf>, Vec<u64>, Agg) {
    let (old, _) = split_children(dir, days, ctr);
    unzip(old)
}

/// Direct children of `dir` (links skipped), split into (untouched for `days`, changed since).
pub fn split_children(dir: &Path, days: u64, ctr: &AtomicU64) -> (Vec<(PathBuf, Agg)>, Vec<(PathBuf, Agg)>) {
    let cutoff = SystemTime::now() - Duration::from_secs(days * 86_400);
    let entries: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(r) => r.flatten().map(|e| e.path()).collect(),
        Err(_) => return (vec![], vec![]),
    };
    let found: Vec<(PathBuf, Agg)> = entries
        .par_iter()
        .filter_map(|p| {
            let md = fs::symlink_metadata(p).ok()?;
            if is_reparse(&md) {
                return None;
            }
            let mut a = path_size(p, ctr);
            a.newest = max_time(a.newest, touched(&md));
            Some((p.clone(), a))
        })
        .collect();
    found.into_iter().partition(|(_, a)| matches!(a.newest, Some(t) if t < cutoff))
}

/// (paths, sizes, total) of a list of measured entries.
pub fn unzip(found: Vec<(PathBuf, Agg)>) -> (Vec<PathBuf>, Vec<u64>, Agg) {
    let mut total = Agg::default();
    let (mut paths, mut sizes) = (vec![], vec![]);
    for (p, a) in found {
        sizes.push(a.bytes);
        total = total.merge(a);
        paths.push(p);
    }
    (paths, sizes, total)
}

pub fn age_days(t: Option<SystemTime>) -> Option<u64> {
    t.and_then(|t| SystemTime::now().duration_since(t).ok()).map(|d| d.as_secs() / 86_400)
}

pub fn human(b: u64) -> String {
    let f = b as f64;
    if f >= 1024.0 * 1024.0 * 1024.0 {
        format!("{:.1} GB", f / 1024f64.powi(3))
    } else if f >= 1024.0 * 1024.0 {
        format!("{:.0} MB", f / 1024f64.powi(2))
    } else if f >= 1024.0 {
        format!("{:.0} KB", f / 1024.0)
    } else {
        format!("{b} B")
    }
}

#[cfg(windows)]
fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// (free, total) bytes of the volume holding `p`.
#[cfg(windows)]
pub fn disk_free(p: &Path) -> (u64, u64) {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let w = wide(p.as_os_str());
    let (mut free, mut total, mut tfree) = (0u64, 0u64, 0u64);
    unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut free, &mut total, &mut tfree) };
    (free, total)
}

/// (free, total) bytes of the volume holding `p`: the mounted disk with the longest matching
/// mount point.
#[cfg(not(windows))]
pub fn disk_free(p: &Path) -> (u64, u64) {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|d| p.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| (d.available_space(), d.total_space()))
        .unwrap_or((0, 0))
}

/// Remove a file or directory tree. Never follows junctions/symlinks (std's remove_dir_all
/// deletes the link, not the target). Read-only attributes are cleared and retried once.
pub fn remove_path(p: &Path) -> Result<(), String> {
    let md = fs::symlink_metadata(p).map_err(|e| e.to_string())?;
    let first = if md.is_dir() && !is_reparse(&md) { fs::remove_dir_all(p) } else if md.is_dir() { fs::remove_dir(p) } else { fs::remove_file(p) };
    if first.is_ok() {
        return Ok(());
    }
    clear_readonly(p);
    let again = if md.is_dir() && !is_reparse(&md) { fs::remove_dir_all(p) } else if md.is_dir() { fs::remove_dir(p) } else { fs::remove_file(p) };
    again.map_err(|e| e.to_string())
}

fn clear_readonly(p: &Path) {
    if let Ok(md) = fs::symlink_metadata(p) {
        if is_reparse(&md) {
            return;
        }
        if is_readonly(&md) {
            let mut perm = md.permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            perm.set_readonly(false);
            let _ = fs::set_permissions(p, perm);
        }
        if md.is_dir() {
            if let Ok(rd) = fs::read_dir(p) {
                for e in rd.flatten() {
                    clear_readonly(&e.path());
                }
            }
        }
    }
}

/// Names (lowercased substrings) of files/folders that hold logins, sessions, saved passwords or
/// browsing history — of browsers AND of command-line tools (gh, npm, huggingface, cloud CLIs...).
const LOGIN_PATTERNS: &[&str] = &[
    "cookie", "login", "credential", "token", "session", "auth.", "auth_", "auth-", "oauth", "password", "passwd", "secret", "keyring",
    "keychain", "history", "web data", "local storage", "indexeddb", "local state", "hosts.yml", ".npmrc",
    ".netrc", ".pypirc", ".git-credentials", "accounts",
];

pub fn is_login_data(name: &std::ffi::OsStr) -> bool {
    let n = name.to_string_lossy().to_lowercase();
    LOGIN_PATTERNS.iter().any(|p| n.contains(p))
}

/// Remove a tree but keep every file/folder whose name looks like login/session data
/// (and the folders leading to them). Adds the number of kept entries to `kept`.
pub fn remove_keeping_logins(p: &Path, kept: &mut u64) -> Result<(), String> {
    if p.file_name().map(is_login_data).unwrap_or(false) {
        *kept += 1;
        return Ok(());
    }
    let md = fs::symlink_metadata(p).map_err(|e| e.to_string())?;
    if is_reparse(&md) || !md.is_dir() {
        return remove_path(p);
    }
    let mut err = None;
    if let Ok(rd) = fs::read_dir(p) {
        for e in rd.flatten() {
            if let Err(x) = remove_keeping_logins(&e.path(), kept) {
                err.get_or_insert(x);
            }
        }
    }
    // the folder stays if something inside was kept (or could not be removed)
    if fs::read_dir(p).map(|mut r| r.next().is_none()).unwrap_or(false) {
        if let Err(x) = fs::remove_dir(p) {
            err.get_or_insert(x.to_string());
        }
    }
    err.map_or(Ok(()), Err)
}

/// Send paths to the Recycle Bin / Trash (undoable).
pub fn trash(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    // Use platform-specific trash implementation
    #[cfg(target_os = "windows")]
    {
        trash_windows(paths)
    }
    #[cfg(not(target_os = "windows"))]
    {
        for p in paths {
            trash_unix(p).map_err(|e| format!("{}: {}", p.display(), e))?;
        }
        Ok(())
    }
}

/// (bytes, items) currently in the Recycle Bin / Trash.
pub fn recycle_bin_size() -> (u64, u64) {
    #[cfg(target_os = "windows")]
    {
        recycle_bin_size_windows()
    }
    #[cfg(not(target_os = "windows"))]
    {
        (0, 0)
    }
}

pub fn empty_recycle_bin() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        empty_recycle_bin_windows()
    }
    #[cfg(not(target_os = "windows"))]
    {
        Err(crate::t!("fsx.not_supported_this_platform").into())
    }
}

#[cfg(target_os = "windows")]
fn trash_windows(paths: &[PathBuf]) -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE, SHFILEOPSTRUCTW};
    let mut buf: Vec<u16> = Vec::new();
    for p in paths {
        buf.extend(p.as_os_str().encode_wide());
        buf.push(0);
    }
    buf.push(0);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: buf.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT | FOF_WANTNUKEWARNING) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    let rc = unsafe { SHFileOperationW(&mut op) };
    if rc != 0 {
        return Err(crate::tf!("fsx.recycle_bin_reported_error_code", rc = format!("{:#x}", rc)));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn recycle_bin_size_windows() -> (u64, u64) {
    use windows_sys::Win32::UI::Shell::{SHQueryRecycleBinW, SHQUERYRBINFO};
    let root = wide(OsStr::new("C:\\"));
    let mut info = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, i64Size: 0, i64NumItems: 0 };
    let rc = unsafe { SHQueryRecycleBinW(root.as_ptr(), &mut info) };
    if rc != 0 {
        return (0, 0);
    }
    (info.i64Size.max(0) as u64, info.i64NumItems.max(0) as u64)
}

#[cfg(target_os = "windows")]
fn empty_recycle_bin_windows() -> Result<(), String> {
    use windows_sys::Win32::UI::Shell::{SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND};
    let root = wide(OsStr::new("C:\\"));
    let rc = unsafe { SHEmptyRecycleBinW(std::ptr::null_mut(), root.as_ptr(), SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND) };
    if rc != 0 && recycle_bin_size_windows().1 > 0 {
        return Err(crate::tf!("fsx.could_not_empty_recycle_bin", rc = format!("{:#x}", rc)));
    }
    Ok(())
}

/// (volume, file number): equal for hardlinks of the same file.
#[cfg(windows)]
pub fn file_id(p: &Path) -> Option<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
    let f = fs::File::open(p).ok()?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    let ok = unsafe { GetFileInformationByHandle(f.as_raw_handle() as _, &mut info) };
    if ok == 0 {
        return None;
    }
    Some((info.dwVolumeSerialNumber as u64, ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64))
}

/// (device, inode): equal for hardlinks of the same file.
#[cfg(not(windows))]
pub fn file_id(p: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let md = fs::metadata(p).ok()?;
    Some((md.dev(), md.ino()))
}

/// Linux: the freedesktop.org Trash of the home volume (`$XDG_DATA_HOME/Trash`), so file
/// managers can restore the item. macOS: Finder, which also records where it came from.
#[cfg(target_os = "linux")]
fn trash_unix(p: &Path) -> Result<(), String> {
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|d| d.is_absolute()).or_else(|| dirs::home_dir().map(|h| h.join(".local/share")));
    let root = data.ok_or("no home directory")?.join("Trash");
    let (files, info) = (root.join("files"), root.join("info"));
    fs::create_dir_all(&files).map_err(|e| e.to_string())?;
    fs::create_dir_all(&info).map_err(|e| e.to_string())?;
    let abs = std::path::absolute(p).map_err(|e| e.to_string())?;
    let base = abs.file_name().ok_or("no file name")?.to_string_lossy().to_string();
    // a free name in Trash/info, claimed atomically (create_new) before the move
    let mut n = 0;
    let (name, mut f) = loop {
        let name = if n == 0 { base.clone() } else { format!("{base}.{n}") };
        match fs::OpenOptions::new().write(true).create_new(true).open(info.join(format!("{name}.trashinfo"))) {
            Ok(f) => break (name, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => n += 1,
            Err(e) => return Err(e.to_string()),
        }
    };
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let hms = secs % 86_400;
    let written = writeln!(
        f,
        "[Trash Info]\nPath={}\nDeletionDate={y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        percent_encode(&abs.to_string_lossy()),
        hms / 3600,
        hms / 60 % 60,
        hms % 60
    );
    drop(f);
    let info_file = info.join(format!("{name}.trashinfo"));
    // rename only works on the same volume; anything else stays where it is
    match written.map_err(|e| e.to_string()).and_then(|_| fs::rename(&abs, files.join(&name)).map_err(|e| e.to_string())) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(info_file);
            Err(e)
        }
    }
}

/// Percent-encodes a path for a .trashinfo file (RFC 2396 unreserved characters and `/` stay).
#[cfg(target_os = "linux")]
fn percent_encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn trash_unix(p: &Path) -> Result<(), String> {
    let abs = std::path::absolute(p).map_err(|e| e.to_string())?;
    let quoted = abs.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let out = std::process::Command::new("osascript")
        .args(["-e", &format!("tell application \"Finder\" to delete POSIX file \"{quoted}\"")])
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Append one line to %LOCALAPPDATA%\rebroom\rebroom-YYYY-MM-DD.log (UTC timestamps).
pub fn log_line(dir: &Path, line: &str) {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    let hms = secs % 86_400;
    let _ = fs::create_dir_all(dir);
    let file = dir.join(format!("rebroom-{y:04}-{m:02}-{d:02}.log"));
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = writeln!(f, "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}Z {line}", hms / 3600, hms / 60 % 60, hms % 60);
    }
}

pub fn log_path(dir: &Path) -> PathBuf {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (y, m, d) = civil_from_days((secs / 86_400) as i64);
    dir.join(format!("rebroom-{y:04}-{m:02}-{d:02}.log"))
}

/// Howard Hinnant's days-from-epoch -> (year, month, day).
pub(crate) fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}
