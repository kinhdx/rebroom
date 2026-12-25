// SPDX-License-Identifier: GPL-3.0-or-later
//! WSL integration: list distros, find VHDX paths, query used space, run fstrim.

use std::process::Command;
use std::time::{Duration, Instant};

#[cfg(windows)]
const DISTRO_ROOT: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Lxss";

/// `wsl.exe` writes UTF-16 to a pipe unless WSL_UTF8=1 is set.
fn wsl() -> Command {
    let mut c = Command::new("wsl");
    c.env("WSL_UTF8", "1");
    c
}

/// Distro info from registry + filesystem.
#[derive(Debug, Clone)]
pub struct Distro {
    pub name: String,
    pub vhdx: std::path::PathBuf,
    pub file_size: u64,
}

impl Distro {
    /// Bytes used inside the distro (`df -B1 /`). This STARTS the distro if it is stopped,
    /// so scanners only call it for distros that are already running.
    pub fn used_space(&self) -> Option<u64> {
        let out = wsl().args(["-d", &self.name, "-u", "root", "df", "-B1", "/"]).output().ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        stdout.lines().nth(1).and_then(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 4 {
                parts[2].parse::<u64>().ok()
            } else {
                None
            }
        })
    }

    pub fn is_running(&self) -> bool {
        running_distros().iter().any(|d| d.eq_ignore_ascii_case(&self.name))
    }
}

/// WSL exists only on Windows.
#[cfg(not(windows))]
pub fn list_distros() -> Vec<Distro> {
    Vec::new()
}

/// Read WSL distro list from registry.
#[cfg(windows)]
pub fn list_distros() -> Vec<Distro> {
    let mut out = Vec::new();
    if let Ok(reg) = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER).open_subkey(DISTRO_ROOT) {
        for name in reg.enum_keys().flatten() {
            let subkey = match reg.open_subkey(&name) {
                Ok(s) => s,
                Err(_) => continue,
            };
            let distro_name: String = subkey.get_value("DistributionName").unwrap_or_else(|_| name.clone());
            let base_path: String = subkey.get_value("BasePath").unwrap_or_default();
            if base_path.is_empty() {
                continue;
            }
            // BasePath may carry the \\?\ prefix; keep it as-is, Windows APIs accept it.
            let vhdx = std::path::Path::new(&base_path).join("ext4.vhdx");
            let file_size = std::fs::metadata(&vhdx).map(|m| m.len()).unwrap_or(0);
            if file_size > 0 {
                out.push(Distro { name: distro_name, vhdx, file_size });
            }
        }
    }
    out
}

/// Run `wsl --shutdown` (stops all running distros and Docker containers).
pub fn wsl_shutdown() -> Result<(), String> {
    let status = wsl().arg("--shutdown").status().map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("wsl --shutdown exited with code {:?}", status.code()))
    }
}

/// Stop one distro only (`wsl --terminate`) and wait until WSL reports it stopped.
pub fn terminate(distro: &str) -> Result<(), String> {
    let out = wsl().args(["--terminate", distro]).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("wsl --terminate {distro}: {}", String::from_utf8_lossy(&out.stdout).trim()));
    }
    let t = Instant::now();
    while running_distros().iter().any(|d| d.eq_ignore_ascii_case(distro)) {
        if t.elapsed() > Duration::from_secs(20) {
            return Err(crate::tf!("wsl.still_running_after_wsl_terminate", distro = distro));
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}

/// Trim free blocks inside the distro (starts it if stopped). util-linux has `fstrim -a`;
/// BusyBox (Alpine-based distros) only trims a given mount point, so fall back to `/`.
pub fn fstrim(distro: &str) -> Result<(), String> {
    let mut last = String::new();
    for args in [&["fstrim", "-av"][..], &["fstrim", "-v", "/"][..]] {
        let out = wsl().args(["-d", distro, "-u", "root"]).args(args).output().map_err(|e| e.to_string())?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        // first line only: keeps the log one line per event
        last = format!("{} exit {:?}: {}", args.join(" "), out.status.code(), err.lines().next().unwrap_or("").trim());
    }
    Err(last)
}

/// Names of running WSL distros.
pub fn running_distros() -> Vec<String> {
    match wsl().args(["--list", "--running", "--quiet"]).output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(|l| l.trim().trim_matches('\0').to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// Check if WSL is available on this system.
pub fn wsl_available() -> bool {
    wsl().arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// `wsl --version` text (UTF-8), if WSL is installed.
pub fn version_text() -> Option<String> {
    let o = wsl().arg("--version").output().ok()?;
    o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
}
