// SPDX-License-Identifier: GPL-3.0-or-later
//! Docker Desktop (WSL-backed) integration: find Docker VHDX files, read `docker system df`,
//! and prune build cache / dangling images / stopped containers. Volumes are never touched.

use std::process::Command;

#[derive(Debug, Clone)]
pub struct DockerVhdx {
    pub name: String,
    pub path: std::path::PathBuf,
    pub file_size: u64,
}

impl DockerVhdx {
    /// Find Docker Desktop VHDX files under `%LOCALAPPDATA%\Docker\wsl\data\` and `...\service\`.
    pub fn find_all() -> Vec<Self> {
        let mut out = Vec::new();
        let local = match std::env::var_os("LOCALAPPDATA") {
            Some(p) => std::path::PathBuf::from(p),
            None => return out,
        };
        let search_dirs = [
            local.join("Docker").join("wsl").join("data"),
            local.join("Docker").join("wsl").join("service"),
        ];
        for dir in &search_dirs {
            if !dir.is_dir() {
                continue;
            }
            if let Ok(rd) = std::fs::read_dir(dir) {
                for entry in rd.flatten() {
                    let path = entry.path();
                    if path.extension().map(|e| e.eq_ignore_ascii_case("vhdx")).unwrap_or(false) {
                        if let Ok(meta) = std::fs::metadata(&path) {
                            let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("docker").to_string();
                            out.push(DockerVhdx { name, path, file_size: meta.len() });
                        }
                    }
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default)]
pub struct DockerDf {
    pub build_cache: u64,
    pub dangling_images: u64,
    pub stopped_containers: u64,
}

/// Check if docker CLI is available.
pub fn docker_df_available() -> bool {
    Command::new("docker").args(["version", "--format", ""]).output().map(|o| o.status.success()).unwrap_or(false)
}

impl DockerDf {
    /// Parse `docker system df --format "{{.Type}}\t{{.Size}}"` output.
    pub fn read() -> Option<Self> {
        let out = Command::new("docker").args(["system", "df", "--format", "{{.Type}}\t{{.Size}}"]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let mut df = DockerDf::default();
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let parts: Vec<&str> = line.split('\t').collect();
            if parts.len() < 2 {
                continue;
            }
            let bytes = parse_docker_size(parts[1]);
            match parts[0].trim() {
                "Build Cache" => df.build_cache = bytes,
                "Images" => df.dangling_images = bytes, // docker system df lists dangling under "Images"
                "Containers" => df.stopped_containers = bytes,
                _ => {}
            }
        }
        Some(df)
    }

    /// Parse `docker image ls --filter dangling=true --format "{{.Size}}"` for dangling.
    pub fn dangling_image_bytes() -> u64 {
        let out = Command::new("docker").args(["image", "ls", "--filter", "dangling=true", "--format", "{{.Size}}"]).output();
        let output = match out { Ok(o) if o.status.success() => o.stdout, _ => return 0 };
        output.split(|&b| b == b'\n').filter(|l| !l.is_empty()).map(|l| parse_docker_size_from_bytes(l)).sum()
    }

    /// Parse `docker container ls --filter status=exited --format "{{.Size}}"` for stopped containers.
    pub fn stopped_container_bytes() -> u64 {
        let out = Command::new("docker").args(["container", "ls", "--filter", "status=exited", "--format", "{{.Size}}"]).output();
        let output = match out { Ok(o) if o.status.success() => o.stdout, _ => return 0 };
        output.split(|&b| b == b'\n').filter(|l| !l.is_empty()).map(|l| parse_docker_size_from_bytes(l)).sum()
    }
}

fn parse_docker_size(s: &str) -> u64 {
    let s = s.trim().trim_end_matches("B").trim_end_matches(' ').trim();
    let (num_str, unit) = if let Some(pos) = s.find(|c: char| c.is_alphabetic()) {
        (&s[..pos], s[pos..].trim())
    } else {
        (s, "")
    };
    let num: f64 = num_str.trim().parse().unwrap_or(0.0);
    match unit {
        "GB" | "G" => (num * 1024.0 * 1024.0 * 1024.0) as u64,
        "MB" | "M" => (num * 1024.0 * 1024.0) as u64,
        "KB" | "K" => (num * 1024.0) as u64,
        "TB" | "T" => (num * 1024.0 * 1024.0 * 1024.0 * 1024.0) as u64,
        _ => num as u64,
    }
}

fn parse_docker_size_from_bytes(b: &[u8]) -> u64 {
    let s = String::from_utf8_lossy(b);
    parse_docker_size(&s)
}

/// Prune Docker resources. `what` selects what to prune.
#[derive(Debug, Clone, Copy)]
pub enum PruneWhat {
    BuildCache,
    DanglingImages,
    StoppedContainers,
}

impl PruneWhat {
    pub fn prune(self) -> Result<u64, String> {
        let freed = match self {
            Self::BuildCache => {
                let out = Command::new("docker").args(["builder", "prune", "-f", "--format", "{{.Size}}"]).output().map_err(|e| e.to_string())?;
                if !out.status.success() { return Err("docker builder prune failed".into()); }
                parse_docker_size(&String::from_utf8_lossy(&out.stdout))
            }
            Self::DanglingImages => {
                let out = Command::new("docker").args(["image", "prune", "-f", "--filter", "dangling=true", "--format", "{{.SizeReclaimed}}"]).output().map_err(|e| e.to_string())?;
                if !out.status.success() { return Err("docker image prune failed".into()); }
                parse_docker_size(&String::from_utf8_lossy(&out.stdout))
            }
            Self::StoppedContainers => {
                let out = Command::new("docker").args(["container", "prune", "-f", "--format", "{{.SizeReclaimed}}"]).output().map_err(|e| e.to_string())?;
                if !out.status.success() { return Err("docker container prune failed".into()); }
                parse_docker_size(&String::from_utf8_lossy(&out.stdout))
            }
        };
        Ok(freed)
    }
}
