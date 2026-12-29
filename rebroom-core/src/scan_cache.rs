// SPDX-License-Identifier: GPL-3.0-or-later
//! Persistent per-directory scan cache.
//!
//! Each entry holds the aggregate of one directory's *direct* files plus the names of its
//! subdirectories. It stays valid while that directory's own modification time is unchanged:
//! NTFS / ext4 / APFS update it when a direct child is added, removed or renamed. Subdirectories
//! are always re-checked, so a change deep in a tree only re-reads the folders that changed.
//!
//! Limitation: a file rewritten in place does not touch its folder's mtime, so its cached size
//! and time can lag until the folder itself changes. To bound that lag every entry expires
//! `MAX_AGE` after it was read from disk. Age-based selection (`older_children`) and the
//! post-delete re-measure never use this cache. Link counts lag in the same way: a name added or
//! removed in another folder does not touch this one.
//!
//! File format (TSV, one directory per line; Win32 forbids control characters in names, so TAB
//! and 0x1F are safe separators):
//! `path \t mtime_ns \t read_at_ns \t bytes \t files \t newest_ns(0 = none) \t links \t subdir names joined by 0x1F`
//! links: `-` = not looked at, else `id:count:bytes` joined by commas

use crate::fsx::Link;
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const HEADER: &str = "rebroom-scan-cache v3";
const SEP: char = '\u{1f}';
/// Entries whose folder changed this recently are not stored: timestamps may be coarse.
const SETTLE: Duration = Duration::from_secs(2);
/// An entry is re-read from disk once it is this old, even if its folder did not change.
const MAX_AGE: Duration = Duration::from_secs(24 * 3600);

#[derive(Clone)]
pub struct Entry {
    pub mtime: u64,
    /// When this folder was last read from disk (reuse keeps the original time).
    pub read_at: u64,
    pub bytes: u64,
    pub files: u64,
    pub newest: u64,
    /// Files with several names; `None` when the folder was read without looking for them.
    pub links: Option<Vec<Link>>,
    pub subdirs: Vec<String>,
}

pub struct Session {
    file: PathBuf,
    old: HashMap<String, Entry>,
    /// Entries seen in this scan (reused or freshly read). Only these are saved, so folders
    /// that disappeared drop out of the file by themselves.
    new: Mutex<HashMap<String, Entry>>,
    pub hits: AtomicU64,
    pub misses: AtomicU64,
}

static SESSION: Mutex<Option<Arc<Session>>> = Mutex::new(None);
static DISABLED: AtomicBool = AtomicBool::new(false);

/// `--no-cache`: every scan reads the disk.
pub fn disable() {
    DISABLED.store(true, Ordering::Relaxed);
}

pub fn nanos(t: SystemTime) -> Option<u64> {
    t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_nanos() as u64)
}

pub fn from_nanos(n: u64) -> Option<SystemTime> {
    (n != 0).then(|| UNIX_EPOCH + Duration::from_nanos(n))
}

/// Start a scan: load the cache file (missing or unreadable = empty cache).
pub fn begin(file: PathBuf) {
    if DISABLED.load(Ordering::Relaxed) {
        return;
    }
    let old = fs::read_to_string(&file).map(|s| parse(&s)).unwrap_or_default();
    let s = Session { file, old, new: Mutex::new(HashMap::new()), hits: AtomicU64::new(0), misses: AtomicU64::new(0) };
    *SESSION.lock().unwrap() = Some(Arc::new(s));
}

pub fn session() -> Option<Arc<Session>> {
    SESSION.lock().unwrap().clone()
}

/// End a scan: write what was seen and return (folders reused, folders read). Idempotent.
pub fn finish() -> Option<(u64, u64)> {
    let s = SESSION.lock().unwrap().take()?;
    let stats = (s.hits.load(Ordering::Relaxed), s.misses.load(Ordering::Relaxed));
    let _ = save(&s);
    Some(stats)
}

impl Session {
    /// Cached entry for `key` if the folder's mtime still matches and the entry is not expired
    /// (and knows the hard links, when `links` asks for them).
    pub fn lookup(&self, key: &str, mtime: u64, links: bool) -> Option<Entry> {
        let fresh_after = nanos(SystemTime::now() - MAX_AGE).unwrap_or(0);
        let e = self.old.get(key).filter(|e| e.mtime == mtime && e.read_at > fresh_after && (!links || e.links.is_some()))?.clone();
        self.hits.fetch_add(1, Ordering::Relaxed);
        self.new.lock().unwrap().insert(key.to_string(), e.clone());
        Some(e)
    }

    /// Record a freshly read folder (skipped while its mtime is too recent to trust).
    pub fn store(&self, key: &str, e: Entry) {
        self.misses.fetch_add(1, Ordering::Relaxed);
        let settled = nanos(SystemTime::now() - SETTLE).map(|lim| e.mtime < lim).unwrap_or(false);
        if settled {
            self.new.lock().unwrap().insert(key.to_string(), e);
        }
    }
}

fn parse(s: &str) -> HashMap<String, Entry> {
    let mut lines = s.lines();
    if lines.next() != Some(HEADER) {
        return HashMap::new();
    }
    lines
        .filter_map(|l| {
            let mut f = l.split('\t');
            let path = f.next()?.to_string();
            let mut num = || f.next()?.parse::<u64>().ok();
            let (mtime, read_at, bytes, files, newest) = (num()?, num()?, num()?, num()?, num()?);
            let links = match f.next()? {
                "-" => None,
                "" => Some(vec![]),
                x => Some(x.split(',').map(parse_link).collect::<Option<Vec<Link>>>()?),
            };
            let subdirs = match f.next()? {
                "" => vec![],
                x => x.split(SEP).map(str::to_string).collect(),
            };
            Some((path, Entry { mtime, read_at, bytes, files, newest, links, subdirs }))
        })
        .collect()
}

fn parse_link(s: &str) -> Option<Link> {
    let mut f = s.split(':');
    Some(Link { id: f.next()?.parse().ok()?, count: f.next()?.parse().ok()?, bytes: f.next()?.parse().ok()? })
}

fn links_field(links: &Option<Vec<Link>>) -> String {
    match links {
        None => "-".into(),
        Some(v) => v.iter().map(|l| format!("{}:{}:{}", l.id, l.count, l.bytes)).collect::<Vec<_>>().join(","),
    }
}

fn save(s: &Session) -> std::io::Result<()> {
    if let Some(dir) = s.file.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = s.file.with_extension("tmp");
    {
        let mut w = std::io::BufWriter::new(fs::File::create(&tmp)?);
        writeln!(w, "{HEADER}")?;
        for (k, e) in s.new.lock().unwrap().iter() {
            let subs = e.subdirs.join(&SEP.to_string());
            writeln!(w, "{k}\t{}\t{}\t{}\t{}\t{}\t{}\t{subs}", e.mtime, e.read_at, e.bytes, e.files, e.newest, links_field(&e.links))?;
        }
        w.flush()?;
    }
    fs::rename(&tmp, &s.file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_survive_the_file_format() {
        for links in [None, Some(vec![]), Some(vec![Link { id: 7, count: 2, bytes: 99 }, Link { id: 8, count: 3, bytes: 1 }])] {
            let line = format!("{HEADER}\n/a\t1\t2\t3\t4\t5\t{}\tx{SEP}y\n", links_field(&links));
            let e = &parse(&line)["/a"];
            assert_eq!((e.links.clone(), e.subdirs.len()), (links, 2));
        }
    }
}
