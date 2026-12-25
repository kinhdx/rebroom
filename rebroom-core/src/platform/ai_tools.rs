// SPDX-License-Identifier: GPL-3.0-or-later
//! Local AI model stores: HF hub repos, Ollama models, LM Studio models.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicU64;

use crate::fsx;

// ============================================================
// Hardlink-aware size
// ============================================================

/// Deduplicated bytes: sum of unique (volume_serial, file_index) pairs.
pub fn unique_bytes(paths: &[std::path::PathBuf], sizes: &[u64]) -> u64 {
    let mut seen: HashMap<(u64, u64), u64> = HashMap::new();
    for (p, &s) in paths.iter().zip(sizes) {
        let key = match fsx::file_id(p) {
            Some(k) => k,
            None => continue,
        };
        *seen.entry(key).or_insert(0) = s.max(*seen.get(&key).unwrap_or(&0));
    }
    seen.values().sum()
}

// ============================================================
// HuggingFace hub
// ============================================================

#[derive(Debug, Clone)]
pub struct HfRepo {
    pub name: String,
    pub path: std::path::PathBuf,
    pub bytes: u64,
    pub files: u64,
    pub last_access: Option<std::time::SystemTime>,
}

impl HfRepo {
    /// HF hub cache: `$HF_HUB_CACHE`, else `$HF_HOME/hub`, else `<home>/.cache/huggingface/hub`
    /// (environment overrides are ignored in test mode).
    pub fn cache_dir(home: &Path, test: bool) -> PathBuf {
        let env = |k: &str| if test { None } else { std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from) };
        env("HF_HUB_CACHE")
            .or_else(|| env("HF_HOME").map(|h| h.join("hub")))
            .unwrap_or_else(|| home.join(".cache").join("huggingface").join("hub"))
    }

    /// One entry per cached repo. Each `models--org--name` (or datasets--, spaces--) folder holds
    /// its blobs, refs and snapshots, so removing the folder removes exactly that repo.
    pub fn list_all(cache: &Path) -> Vec<Self> {
        let mut out = Vec::new();
        let ctr = AtomicU64::new(0);
        if let Ok(rd) = std::fs::read_dir(cache) {
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_dir() { continue; }
                let Some(dir) = p.file_name().and_then(|s| s.to_str()) else { continue };
                let Some((kind, id)) = ["models", "datasets", "spaces"]
                    .iter()
                    .find_map(|k| dir.strip_prefix(&format!("{k}--")).map(|id| (*k, id)))
                else {
                    continue;
                };
                let repo_name = match kind {
                    "models" => id.replace("--", "/"),
                    k => format!("{} ({})", id.replace("--", "/"), k.trim_end_matches('s')),
                };
                let agg = fsx::dir_size(&p, &ctr);
                if agg.bytes == 0 { continue; }
                out.push(HfRepo {
                    name: repo_name,
                    path: p,
                    bytes: agg.bytes,
                    files: agg.files,
                    last_access: agg.newest,
                });
            }
        }
        out
    }
}

// ============================================================
// Ollama
// ============================================================

#[derive(Debug, Clone)]
pub struct OllamaModel {
    pub name: String,
    pub path: std::path::PathBuf,
    pub bytes: u64,
}

impl OllamaModel {
    /// Parse `ollama list` text output: NAME  SIZE  MODIFIED
    pub fn list_all() -> Vec<Self> {
        let out = match Command::new("ollama").args(["list"]).output() {
            Ok(o) if o.status.success() => o.stdout,
            _ => return Vec::new(),
        };
        let text = match std::str::from_utf8(&out) { Ok(s) => s, Err(_) => return Vec::new() };
        let mut out = Vec::new();
        for line in text.lines().skip(1) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() < 3 { continue; }
            let name = parts[0].to_string();
            // columns: NAME ID SIZE UNIT MODIFIED... ("4.7 GB" is two tokens)
            let bytes = parts.get(2).zip(parts.get(3)).map(|(n, u)| parse_size(&format!("{n}{u}"))).unwrap_or(0);
            // manifest: registry.ollama.ai/<namespace or "library">/<model>/<tag>
            let (model, tag) = name.split_once(':').unwrap_or((&name, "latest"));
            let mut path = std::env::var_os("OLLAMA_MODELS")
                .map(PathBuf::from)
                .or_else(|| dirs::home_dir().map(|h| h.join(".ollama").join("models")))
                .unwrap_or_default()
                .join("manifests")
                .join("registry.ollama.ai");
            if !model.contains('/') {
                path.push("library");
            }
            path.push(model);
            path.push(tag);
            out.push(OllamaModel { name, path, bytes });
        }
        out
    }

    pub fn remove(&self) -> Result<u64, String> {
        let out = Command::new("ollama").args(["rm", &self.name]).output().map_err(|e| e.to_string())?;
        if out.status.success() { Ok(self.bytes) } else {
            let err = String::from_utf8_lossy(&out.stderr);
            Err(format!("ollama rm {}: {}", self.name, err.trim()))
        }
    }
}

// ============================================================
// LM Studio
// ============================================================

#[derive(Debug, Clone)]
pub struct LmStudioModel {
    pub name: String,
    pub path: std::path::PathBuf,
    pub bytes: u64,
}

impl LmStudioModel {
    /// Models live in `<root>/models/<publisher>/<model>/`, root being `~/.lmstudio` (0.3+)
    /// or `~/.cache/lm-studio` (older releases).
    pub fn list_all(home: &Path) -> Vec<Self> {
        let mut out = Vec::new();
        let ctr = AtomicU64::new(0);
        let subdirs = |d: &Path| -> Vec<PathBuf> {
            std::fs::read_dir(d)
                .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| std::fs::symlink_metadata(p).map(|m| m.is_dir()).unwrap_or(false)).collect())
                .unwrap_or_default()
        };
        for root in [home.join(".lmstudio").join("models"), home.join(".cache").join("lm-studio").join("models")] {
            for publisher in subdirs(&root) {
                for p in subdirs(&publisher) {
                    let agg = fsx::dir_size(&p, &ctr);
                    if agg.bytes == 0 { continue; }
                    let name = format!(
                        "{}/{}",
                        publisher.file_name().unwrap_or_default().to_string_lossy(),
                        p.file_name().unwrap_or_default().to_string_lossy()
                    );
                    out.push(LmStudioModel { name, path: p, bytes: agg.bytes });
                }
            }
        }
        out
    }

    /// LM Studio holds loaded model files open; deleting under it would leave a half-removed model.
    pub fn app_running(in_use: &[(PathBuf, String)]) -> bool {
        in_use.iter().any(|(_, who)| {
            let w = who.to_lowercase();
            w.starts_with("lm studio") || w.starts_with("lms.exe")
        })
    }
}

// ============================================================
// Helpers
// ============================================================

/// "4.7GB" → bytes (Ollama prints decimal units: 1 GB = 10^9 B). The fraction is kept.
fn parse_size(s: &str) -> u64 {
    let s = s.trim();
    let split = s.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    let n: f64 = num.parse().unwrap_or(0.0);
    let mult = match unit.trim().to_ascii_uppercase().as_str() {
        "KB" | "K" => 1e3,
        "MB" | "M" => 1e6,
        "GB" | "G" => 1e9,
        "TB" | "T" => 1e12,
        _ => 1.0,
    };
    (n * mult) as u64
}

#[cfg(test)]
mod tests {
    use super::{parse_size, LmStudioModel};
    use std::path::PathBuf;

    #[test]
    fn lm_studio_detected_by_process_name() {
        let p = |who: &str| vec![(PathBuf::from("c:\\x"), who.to_string())];
        assert!(LmStudioModel::app_running(&p("LM Studio.exe (PID 42)")));
        assert!(LmStudioModel::app_running(&p("lms.exe (PID 7)")));
        assert!(!LmStudioModel::app_running(&p("lmsys.exe (PID 7)")));
        assert!(!LmStudioModel::app_running(&p("code.exe (PID 1)")));
    }

    #[test]
    fn ollama_sizes_keep_the_fraction() {
        assert_eq!(parse_size("4.7GB"), 4_700_000_000);
        assert_eq!(parse_size("274 MB"), 274_000_000);
        assert_eq!(parse_size("12"), 12);
        assert_eq!(parse_size("?"), 0);
    }
}
