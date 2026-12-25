// SPDX-License-Identifier: GPL-3.0-or-later
//! VHDX compact for one WSL distro:
//! refuse if this or any other distro runs → free-space check → fstrim → stop WSL (nothing else is running
//! by then) → wait until the VHDX is released → Optimize-VHD, falling back to diskpart, run through a
//! UAC-elevated helper (the app itself never runs as admin) → measure the file again.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::platform::wsl::{self, Distro};

/// Result of a compact operation on one VHDX (sizes measured on the file itself).
#[derive(Debug, Clone)]
pub struct CompactResult {
    pub file_size_before: u64,
    pub file_size_after: u64,
    /// Bytes used inside the distro after fstrim.
    pub used: Option<u64>,
    /// "Optimize-VHD" or "diskpart (...)".
    pub method: String,
    /// Suggested command to make the VHDX shrink by itself, when this WSL supports it.
    pub sparse_hint: Option<String>,
}

/// True when this WSL build offers `wsl --manage <distro> --set-sparse`.
pub fn sparse_supported() -> bool {
    let out = Command::new("wsl").env("WSL_UTF8", "1").arg("--help").output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).contains("--set-sparse")).unwrap_or(false)
}

pub fn sparse_command(distro_name: &str) -> String {
    format!("wsl --manage \"{distro_name}\" --set-sparse true")
}

/// Registry BasePath values may carry the `\\?\` prefix, which Optimize-VHD and diskpart reject.
fn plain(p: &Path) -> PathBuf {
    let s = p.to_string_lossy();
    PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s).to_string())
}

/// Free bytes on the drive containing `p`.
pub fn free_on_drive(p: &Path) -> u64 {
    let p = plain(p);
    let drive = p.components().next().map(|c| format!("{}\\", c.as_os_str().to_string_lossy())).unwrap_or_else(|| "C:\\".into());
    crate::fsx::disk_free(Path::new(&drive)).0
}

/// Format a VHDX size description: "file_size/used · X reclaimable"
pub fn human_vhdx(file_size: u64, used: Option<u64>) -> String {
    match used {
        Some(u) => crate::tf!("compact.reclaimable", file = crate::fsx::human(file_size), used = crate::fsx::human(u), reclaim = crate::fsx::human(file_size.saturating_sub(u))),
        None => crate::tf!("compact.distro_stopped_not_measured", size = crate::fsx::human(file_size)),
    }
}

fn file_len(p: &Path) -> Result<u64, String> {
    std::fs::metadata(p).map(|m| m.len()).map_err(|e| format!("{}: {e}", p.display()))
}

/// Full compact of a single WSL distro VHDX.
pub fn compact_vhdx(distro: &Distro) -> Result<CompactResult, String> {
    let vhdx = plain(&distro.vhdx);
    let file_size_before = file_len(&vhdx)?;
    let free = free_on_drive(&vhdx);
    if free < file_size_before {
        return Err(crate::tf!("compact.not_enough_free_space_vhdx", need = crate::fsx::human(file_size_before), free = crate::fsx::human(free)));
    }

    // WSL keeps every distro's disk attached until the whole utility VM stops, so the VHDX is
    // only released by `wsl --shutdown`. Never stop the user's other distros (Docker...) for them.
    // The target itself must be stopped too: whatever runs inside it (Docker containers,
    // shells, editors) belongs to the user, so rebroom never stops it on their behalf.
    if distro.is_running() {
        return Err(crate::tf!("compact.running_stop_wsl_terminate_try", name = distro.name));
    }
    let others = other_running(&distro.name);
    if !others.is_empty() {
        return Err(crate::tf!("compact.other_distros_running_compacting_shuts", names = others.join(", ")));
    }

    // 1. Start the distro (nothing of the user's runs in it), tell ext4 which blocks are free,
    //    then measure what is really used.
    let used = match wsl::fstrim(&distro.name).map(|_| distro.used_space()) {
        Ok(u) => u,
        Err(e) => {
            let _ = wsl::terminate(&distro.name); // leave it stopped, as we found it
            return Err(e);
        }
    };

    // 2. Stop WSL so the disk is released — only if nothing else started meanwhile.
    wsl::terminate(&distro.name)?;
    let others = other_running(&distro.name);
    if !others.is_empty() {
        return Err(crate::tf!("compact.another_distro_just_started_compacting", names = others.join(", ")));
    }
    wsl::wsl_shutdown()?;
    wait_released(&vhdx, Duration::from_secs(30))?;

    // 3. Compact.
    let method = optimize(&vhdx)?;

    let file_size_after = file_len(&vhdx)?;
    Ok(CompactResult {
        file_size_before,
        file_size_after,
        used,
        method,
        sparse_hint: sparse_supported().then(|| sparse_command(&distro.name)),
    })
}

fn other_running(name: &str) -> Vec<String> {
    wsl::running_distros().into_iter().filter(|d| !d.eq_ignore_ascii_case(name)).collect()
}

/// Wait until nobody holds the file open (WSL detaches the disk shortly after terminate).
#[cfg(not(windows))]
fn wait_released(_: &Path, _: Duration) -> Result<(), String> {
    Err(crate::t!("fsx.not_supported_this_platform").into())
}

/// Wait until nobody holds the file open (WSL detaches the disk shortly after terminate).
#[cfg(windows)]
fn wait_released(p: &Path, max: Duration) -> Result<(), String> {
    use std::os::windows::fs::OpenOptionsExt;
    let t = std::time::Instant::now();
    loop {
        // read access + no sharing: fails while WSL still has the disk attached
        if std::fs::OpenOptions::new().read(true).share_mode(0).open(p).is_ok() {
            return Ok(());
        }
        if t.elapsed() > max {
            return Err(crate::t!("compact.wsl_still_holds_vhdx_file").into());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[cfg(windows)]
fn is_admin() -> bool {
    unsafe { windows_sys::Win32::UI::Shell::IsUserAnAdmin() != 0 }
}

#[cfg(not(windows))]
fn is_admin() -> bool {
    false
}

/// PowerShell run with admin rights: Optimize-VHD, else diskpart; on a diskpart failure the
/// disk is detached again. Writes the method used (or the errors) to `result`.
fn helper_script(vhdx: &Path, result: &Path) -> String {
    let q = |p: &Path| p.display().to_string().replace('\'', "''");
    format!(
        r#"$ErrorActionPreference = 'Stop'
$vhdx = '{vhdx}'; $res = '{res}'
function Run-Diskpart($cmds) {{
  $f = [IO.Path]::GetTempFileName(); Set-Content -Path $f -Value $cmds -Encoding Default
  $o = diskpart /s $f | Out-String; $c = $LASTEXITCODE; Remove-Item $f
  if ($c -ne 0) {{ throw "diskpart exit ${{c}}: $o" }}
}}
try {{ Optimize-VHD -Path $vhdx -Mode Full; Set-Content $res 'Optimize-VHD'; exit 0 }} catch {{ $e1 = $_.Exception.Message }}
try {{
  Run-Diskpart "select vdisk file=`"$vhdx`"`r`nattach vdisk readonly`r`ncompact vdisk`r`ndetach vdisk"
  Set-Content $res "diskpart (Optimize-VHD: $e1)"; exit 0
}} catch {{
  $e2 = $_.Exception.Message
  try {{ Run-Diskpart "select vdisk file=`"$vhdx`"`r`ndetach vdisk" }} catch {{}}
  Set-Content $res "FAIL Optimize-VHD: $e1 | diskpart: $e2"; exit 1
}}
"#,
        vhdx = q(vhdx),
        res = q(result)
    )
}

fn optimize(vhdx: &Path) -> Result<String, String> {
    let result = std::env::temp_dir().join(format!("rebroom-compact-{}.txt", std::process::id()));
    let _ = std::fs::remove_file(&result);
    let encoded = ps_encode(&helper_script(vhdx, &result));
    let out = if is_admin() {
        Command::new("powershell").args(["-NoProfile", "-EncodedCommand", &encoded]).output()
    } else {
        // One UAC prompt; the elevated helper's exit code is passed back.
        let launcher = format!(
            "$p = Start-Process -FilePath powershell.exe -Verb RunAs -Wait -PassThru -WindowStyle Hidden -ArgumentList '-NoProfile -EncodedCommand {encoded}'; exit $p.ExitCode"
        );
        Command::new("powershell").args(["-NoProfile", "-Command", &launcher]).output()
    }
    .map_err(|e| e.to_string())?;
    let detail = std::fs::read_to_string(&result).map(|s| s.trim().to_string()).unwrap_or_default();
    let _ = std::fs::remove_file(&result);
    if out.status.success() {
        Ok(if detail.is_empty() { "Optimize-VHD/diskpart".into() } else { detail })
    } else if detail.is_empty() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
        Err(crate::tf!("compact.compact_step_could_not_run", err = err))
    } else {
        Err(detail)
    }
}

/// `-EncodedCommand` payload: base64 of the UTF-16LE script (no quoting issues).
fn ps_encode(script: &str) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let bytes: Vec<u8> = script.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let mut s = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}
