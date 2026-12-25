// SPDX-License-Identifier: GPL-3.0-or-later
//! Undo journal: every cleanup writes one line per path to `<logdir>/undo.tsv`, so the last cleanup
//! can be shown again and what went to the Recycle Bin / Trash can be put back.
//!
//! Only `trash` entries can be restored. Deleted caches are gone for good (the tools rebuild or
//! download them again); process ends, prunes and compaction cannot be undone either. A restore
//! touches nothing but entries of this journal, matches them by original path in the bin and never
//! overwrites something that exists at the original place again.

use crate::model::Ctx;
use crate::{t, tf};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const FILE: &str = "undo.tsv";

/// What happened to one path (or, for `Other`, one item without a path).
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    /// Moved to the Recycle Bin / Trash: can be restored.
    Trash,
    /// Removed for good.
    Delete,
    /// Put back by `rebroom undo`.
    Restored,
    /// Any other action (`Kill`, `DockerPruneBuild`...): the action name.
    Other(String),
}

impl Kind {
    fn as_str(&self) -> &str {
        match self {
            Kind::Trash => "trash",
            Kind::Delete => "delete",
            Kind::Restored => "restored",
            Kind::Other(a) => a,
        }
    }
    fn parse(s: &str) -> Kind {
        match s {
            "trash" => Kind::Trash,
            "delete" => Kind::Delete,
            "restored" => Kind::Restored,
            a => Kind::Other(a.to_string()),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub session: u64,
    pub kind: Kind,
    pub bytes: u64,
    /// The original path; for `Other` the item title.
    pub what: String,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Tabs, newlines and `%` would break a line of the journal.
fn esc(s: &str) -> String {
    s.replace('%', "%25").replace('\t', "%09").replace('\n', "%0A").replace('\r', "%0D")
}
fn unesc(s: &str) -> String {
    s.replace("%09", "\t").replace("%0A", "\n").replace("%0D", "\r").replace("%25", "%")
}

/// Appends one entry. Lines carry the profile they belong to, so test runs on a `--home` tree never
/// show up in the real profile's undo.
pub fn record(ctx: &Ctx, session: u64, kind: Kind, bytes: u64, what: &str) {
    let _ = fs::create_dir_all(&ctx.logdir);
    let path = ctx.logdir.join(FILE);
    let new = !path.exists();
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        if new {
            let _ = writeln!(f, "# rebroom undo journal v1: session, profile, test, kind, bytes, path or title");
        }
        let _ = writeln!(f, "{session}\t{}\t{}\t{}\t{bytes}\t{}", esc(&ctx.home.to_string_lossy()), ctx.test as u8, kind.as_str(), esc(what));
    }
}

/// Entries of the most recent cleanup of this profile.
pub fn last_session(ctx: &Ctx) -> Vec<Entry> {
    let Ok(src) = fs::read_to_string(ctx.logdir.join(FILE)) else { return vec![] };
    let home = ctx.home.to_string_lossy();
    let mine: Vec<Entry> = src
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let f: Vec<&str> = l.split('\t').collect();
            if f.len() != 6 || unesc(f[1]) != home || f[2] != (ctx.test as u8).to_string() {
                return None;
            }
            Some(Entry { session: f[0].parse().ok()?, kind: Kind::parse(f[3]), bytes: f[4].parse().unwrap_or(0), what: unesc(f[5]) })
        })
        .collect();
    let Some(last) = mine.iter().filter(|e| e.kind != Kind::Restored).map(|e| e.session).max() else { return vec![] };
    let restored: Vec<String> = mine.iter().filter(|e| e.session == last && e.kind == Kind::Restored).map(|e| e.what.clone()).collect();
    mine.into_iter().filter(|e| e.session == last && e.kind != Kind::Restored && !(e.kind == Kind::Trash && restored.contains(&e.what))).collect()
}

/// Puts one trashed path back. Err(reason) leaves everything as it was.
pub fn restore(ctx: &Ctx, e: &Entry) -> Result<(), String> {
    let orig = PathBuf::from(&e.what);
    let bin = if cfg!(windows) { t!("scan.recycle_bin") } else { t!("scan.trash") };
    if fs::symlink_metadata(&orig).is_ok() {
        return Err(tf!("undo.already_exists", bin = bin));
    }
    let (item, meta) = find_in_bin(&orig, e.session).ok_or_else(|| tf!("undo.not_in_bin", bin = bin))?;
    if let Some(parent) = orig.parent() {
        fs::create_dir_all(parent).map_err(|x| x.to_string())?;
    }
    fs::rename(&item, &orig).map_err(|x| x.to_string())?;
    let _ = fs::remove_file(meta);
    record(ctx, e.session, Kind::Restored, e.bytes, &e.what);
    Ok(())
}

/// Windows: `<drive>\$Recycle.Bin\<SID>\$I…` holds the original path and deletion time of `$R…`.
/// Returns (`$R` item, `$I` file) of the newest match deleted at or after the session started.
#[cfg(windows)]
fn find_in_bin(orig: &Path, session: u64) -> Option<(PathBuf, PathBuf)> {
    let drive = match orig.components().next()? {
        std::path::Component::Prefix(p) => p.as_os_str().to_string_lossy().to_string(),
        _ => return None,
    };
    let want = orig.to_string_lossy().to_lowercase();
    let mut best: Option<(u64, PathBuf, PathBuf)> = None;
    for user in fs::read_dir(format!("{drive}\\$Recycle.Bin")).ok()?.flatten() {
        let Ok(rd) = fs::read_dir(user.path()) else { continue };
        for f in rd.flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            if !name.starts_with("$I") {
                continue;
            }
            let Some((when, path)) = fs::read(f.path()).ok().and_then(|b| parse_recycle_info(&b)) else { continue };
            if path.to_lowercase() != want || when + 5 < session {
                continue;
            }
            if best.as_ref().map(|(w, _, _)| when > *w).unwrap_or(true) {
                best = Some((when, user.path().join(format!("$R{}", &name[2..])), f.path()));
            }
        }
    }
    best.filter(|(_, r, _)| fs::symlink_metadata(r).is_ok()).map(|(_, r, i)| (r, i))
}

/// `$I` file: version (1 or 2), item size, deletion FILETIME, then the original path in UTF-16
/// (version 2: length-prefixed; version 1: fixed 260 characters). Returns (unix seconds, path).
#[cfg(any(windows, test))]
fn parse_recycle_info(b: &[u8]) -> Option<(u64, String)> {
    let u64_at = |i: usize| b.get(i..i + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()));
    let version = u64_at(0)?;
    let ft = u64_at(16)?;
    let (start, chars) = match version {
        2 => (28, u32::from_le_bytes(b.get(24..28)?.try_into().ok()?) as usize),
        1 => (24, 260),
        _ => return None,
    };
    let raw = b.get(start..start + chars * 2).or_else(|| b.get(start..))?;
    let units: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|u| *u != 0).collect();
    let unix = (ft / 10_000_000).checked_sub(11_644_473_600)?;
    Some((unix, String::from_utf16(&units).ok()?))
}

/// Linux: the freedesktop Trash this program writes to (`$XDG_DATA_HOME/Trash`).
#[cfg(target_os = "linux")]
fn find_in_bin(orig: &Path, session: u64) -> Option<(PathBuf, PathBuf)> {
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).filter(|d| d.is_absolute()).or_else(|| dirs::home_dir().map(|h| h.join(".local/share")))?;
    let root = data.join("Trash");
    let want = orig.to_string_lossy().to_string();
    let mut best: Option<(SystemTime, PathBuf, PathBuf)> = None;
    for f in fs::read_dir(root.join("info")).ok()?.flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        let Some(stem) = name.strip_suffix(".trashinfo") else { continue };
        let Ok(text) = fs::read_to_string(f.path()) else { continue };
        let Some(p) = text.lines().find_map(|l| l.strip_prefix("Path=")) else { continue };
        if percent_decode(p) != want {
            continue;
        }
        // the .trashinfo file is written when the item is trashed: older ones belong to someone else
        let when = f.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
        if when < UNIX_EPOCH + std::time::Duration::from_secs(session.saturating_sub(5)) {
            continue;
        }
        if best.as_ref().map(|(w, _, _)| when > *w).unwrap_or(true) {
            best = Some((when, root.join("files").join(stem), f.path()));
        }
    }
    best.filter(|(_, r, _)| fs::symlink_metadata(r).is_ok()).map(|(_, r, i)| (r, i))
}

#[cfg(target_os = "linux")]
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn find_in_bin(_: &Path, _: u64) -> Option<(PathBuf, PathBuf)> {
    None
}

/// "2026-12-14 09:05 UTC"
pub fn when(session: u64) -> String {
    let (y, m, d) = crate::fsx::civil_from_days((session / 86_400) as i64);
    let s = session % 86_400;
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} UTC", s / 3600, s / 60 % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_keeps_profiles_apart_and_hides_restored_entries() {
        let dir = std::env::temp_dir().join(format!("rebroom-undo-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mk = |home: &str, test: bool| Ctx {
            home: PathBuf::from(home),
            local: PathBuf::new(),
            roaming: PathBuf::new(),
            cache: PathBuf::new(),
            temp: PathBuf::new(),
            logdir: dir.clone(),
            test,
        };
        let (real, fake) = (mk("/home/a", false), mk("/tmp/fakehome", true));
        record(&real, 100, Kind::Trash, 5, "/home/a/x\twith tab");
        record(&real, 200, Kind::Trash, 7, "/home/a/y");
        record(&real, 200, Kind::Delete, 9, "/home/a/cache");
        record(&real, 200, Kind::Other("Kill".into()), 1, "node (vite)");
        record(&fake, 300, Kind::Trash, 3, "/tmp/fakehome/z");
        let last = last_session(&real);
        assert_eq!(last.len(), 3, "only the newest session of this profile: {last:?}");
        assert!(last.iter().all(|e| e.session == 200));
        assert_eq!(last_session(&fake).len(), 1);
        record(&real, 200, Kind::Restored, 7, "/home/a/y");
        assert!(last_session(&real).iter().all(|e| e.kind != Kind::Trash), "a restored entry is not offered again");
        record(&real, 400, Kind::Trash, 5, "/home/a/x\twith tab");
        assert_eq!(last_session(&real)[0].what, "/home/a/x\twith tab");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_both_recycle_bin_info_versions() {
        let path: Vec<u8> = "C:\\a\\b.mp4".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let ft: u64 = (1_765_000_000 + 11_644_473_600) * 10_000_000;
        let mut v2 = vec![2, 0, 0, 0, 0, 0, 0, 0];
        v2.extend(1234u64.to_le_bytes());
        v2.extend(ft.to_le_bytes());
        v2.extend(((path.len() / 2 + 1) as u32).to_le_bytes());
        v2.extend(&path);
        v2.extend([0, 0]);
        assert_eq!(parse_recycle_info(&v2), Some((1_765_000_000, "C:\\a\\b.mp4".to_string())));
        let mut v1 = vec![1, 0, 0, 0, 0, 0, 0, 0];
        v1.extend(1234u64.to_le_bytes());
        v1.extend(ft.to_le_bytes());
        v1.extend(&path);
        v1.resize(24 + 520, 0);
        assert_eq!(parse_recycle_info(&v1), Some((1_765_000_000, "C:\\a\\b.mp4".to_string())));
        assert_eq!(parse_recycle_info(&[9; 40]), None);
    }
}
