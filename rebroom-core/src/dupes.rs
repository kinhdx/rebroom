// SPDX-License-Identifier: GPL-3.0-or-later
//! Duplicate finder: size -> hardlink dedupe -> xxh3 of head+tail -> xxh3-128 of the whole file.
//! Report-oriented: deletion goes to the Recycle Bin, and nothing is pre-selected.

use crate::fsx;
use crate::{t, tf};
use crate::model::{Action, Cat, Ctx, Item, Marker, Shared};
use crate::scan::{classify, rel, OFFLOAD_MARKER};
use rayon::prelude::*;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::SystemTime;
use xxhash_rust::xxh3::{xxh3_64, Xxh3};

const MIN_SIZE: u64 = 1024 * 1024; // ignore files under 1 MB (not worth it, and slower)
const PROBE: usize = 16 * 1024;
const USER_DIRS: &[&str] = &["Documents", "Downloads", "Desktop", "Pictures", "Videos", "Music", "OneDrive"];
const SKIP: &[&str] = &[".git", ".hg", ".svn", "node_modules", "appdata", "$recycle.bin"];

struct F {
    path: PathBuf,
    size: u64,
    /// content age (copies keep it) — used to suggest the original as keeper
    mtime: Option<SystemTime>,
    /// max(created, modified) — re-checked before removal
    touched: Option<SystemTime>,
}

fn walk(dir: &Path, ctr: &AtomicU64, out: &Mutex<Vec<F>>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    let mut files = HashSet::new();
    let mut exts = HashSet::new();
    let mut subs = Vec::new();
    let mut local = Vec::new();
    for e in rd.flatten() {
        let Ok(md) = e.metadata() else { continue };
        // Links are not followed, and hashing an online-only file would make the sync program
        // download it. Synced files that are on this disk are compared like any other.
        if fsx::is_link_or_remote(&md) {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_lowercase();
        if md.is_dir() {
            subs.push((name, e.path()));
        } else {
            ctr.fetch_add(1, Ordering::Relaxed);
            if md.len() >= MIN_SIZE {
                local.push(F { path: e.path(), size: md.len(), mtime: md.modified().ok(), touched: fsx::touched(&md) });
            }
            if let Some(x) = Path::new(&name).extension() {
                exts.insert(x.to_string_lossy().to_string());
            }
            files.insert(name);
        }
    }
    if files.contains(&OFFLOAD_MARKER.to_lowercase()) {
        return;
    }
    out.lock().unwrap().extend(local);
    // dependency/build folders are regenerable: their "duplicates" are noise
    let next: Vec<PathBuf> = subs
        .into_iter()
        .filter(|(n, p)| !SKIP.contains(&n.as_str()) && classify(n, &files, &exts, p).is_none())
        .map(|(_, p)| p)
        .collect();
    next.par_iter().for_each(|p| walk(p, ctr, out));
}

fn head_tail_hash(p: &Path, size: u64) -> Option<u64> {
    let mut f = fs::File::open(p).ok()?;
    let mut buf = vec![0u8; PROBE * 2];
    let n1 = f.read(&mut buf[..PROBE]).ok()?;
    let mut n = n1;
    if size > (PROBE * 2) as u64 {
        f.seek(SeekFrom::End(-(PROBE as i64))).ok()?;
        n += f.read(&mut buf[n1..]).ok()?;
    }
    Some(xxh3_64(&buf[..n]))
}

fn full_hash(p: &Path) -> Option<u128> {
    let mut f = fs::File::open(p).ok()?;
    let mut h = Xxh3::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.digest128())
}

pub fn scan(ctx: &Ctx, sh: &Shared) {
    let c = Cat::Dupes;
    let ctr = &sh.files[c as usize];
    let roots: Vec<PathBuf> = if ctx.test {
        vec![ctx.home.clone()]
    } else {
        USER_DIRS.iter().map(|d| ctx.home.join(d)).filter(|p| p.is_dir()).collect()
    };
    sh.set_phase(c, t!("dupes.listing_files_1_mb"));
    let all = Mutex::new(Vec::new());
    roots.par_iter().for_each(|r| walk(r, ctr, &all));
    let all = all.into_inner().unwrap();

    // 1) same size
    let mut by_size: HashMap<u64, Vec<F>> = HashMap::new();
    for f in all {
        by_size.entry(f.size).or_default().push(f);
    }
    let cands: Vec<Vec<F>> = by_size.into_values().filter(|v| v.len() > 1).collect();

    // 2) hardlinks are the same file on disk: keep one per (volume, index)
    let cands: Vec<Vec<F>> = cands
        .into_par_iter()
        .map(|v| {
            let mut seen = HashSet::new();
            v.into_iter().filter(|f| fsx::file_id(&f.path).map(|id| seen.insert(id)).unwrap_or(true)).collect::<Vec<_>>()
        })
        .filter(|v| v.len() > 1)
        .collect();

    // 3) head+tail hash
    let total: usize = cands.iter().map(|v| v.len()).sum();
    let doneh = AtomicUsize::new(0);
    sh.set_phase(c, tf!("dupes.quick_comparing_files_equal_size", total = total));
    let stage2: Vec<Vec<F>> = cands
        .into_par_iter()
        .flat_map_iter(|v| {
            let size = v[0].size;
            let mut m: HashMap<u64, Vec<F>> = HashMap::new();
            for f in v {
                doneh.fetch_add(1, Ordering::Relaxed);
                if let Some(h) = head_tail_hash(&f.path, size) {
                    m.entry(h).or_default().push(f);
                }
            }
            m.into_values().filter(|g| g.len() > 1)
        })
        .collect();

    // 4) full content hash
    let total2: usize = stage2.iter().map(|v| v.len()).sum();
    let bytes2: u64 = stage2.iter().map(|v| v[0].size * v.len() as u64).sum();
    sh.set_phase(c, tf!("dupes.comparing_full_content_files", total = total2, size = fsx::human(bytes2)));
    let groups: Vec<Vec<F>> = stage2
        .into_par_iter()
        .flat_map_iter(|v| {
            let mut m: HashMap<u128, Vec<F>> = HashMap::new();
            for f in v {
                if let Some(h) = full_hash(&f.path) {
                    m.entry(h).or_default().push(f);
                }
            }
            m.into_values().filter(|g| g.len() > 1)
        })
        .collect();

    let mut groups = groups;
    groups.sort_by_key(|g| std::cmp::Reverse(g[0].size * (g.len() as u64 - 1)));
    for (gi, mut g) in groups.into_iter().enumerate() {
        // keeper suggestion: the oldest copy (usually the original)
        g.sort_by_key(|f| f.mtime);
        let n = g.len();
        for (i, f) in g.into_iter().enumerate() {
            let name = f.path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let mut it = Item::new(Cat::Dupes, name, Action::Trash);
            it.detail = f.path.parent().map(|p| rel(ctx, p)).unwrap_or_default();
            it.note = if i == 0 { tf!("dupes.group_identical_copies_oldest_copy", num = gi + 1, n = n) } else { tf!("dupes.group_identical_copies", num = gi + 1, n = n) };
            it.group = gi as u64 + 1;
            it.keeper = i == 0;
            it.bytes = f.size;
            it.files = 1;
            it.newest = f.touched;
            it.sizes = vec![f.size];
            it.markers = vec![Marker::None];
            it.paths = vec![f.path];
            sh.push(it);
        }
    }
    sh.set_phase(c, "");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run by hand on a machine with a real sync folder (it cannot be faked):
    /// `REBROOM_SYNC_DIR=<folder> cargo test -- --ignored --nocapture walks_a_real_sync_folder`.
    /// Prints how many files the duplicate search sees there, to compare with a count made
    /// outside the program.
    #[test]
    #[ignore]
    fn walks_a_real_sync_folder() {
        let dir = std::env::var_os("REBROOM_SYNC_DIR").expect("set REBROOM_SYNC_DIR");
        let (ctr, out) = (AtomicU64::new(0), Mutex::new(Vec::new()));
        walk(Path::new(&dir), &ctr, &out);
        println!("files seen: {}", ctr.load(Ordering::Relaxed));
    }
}