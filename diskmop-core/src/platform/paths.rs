// SPDX-License-Identifier: GPL-3.0-or-later
//! Cross-platform well-known paths: home, config, cache, data, XDG on Linux,
//! Library/Caches on macOS, LOCALAPPDATA/APPDATA on Windows.

use std::path::PathBuf;

/// Cache dir following XDG on Linux, Library/Caches on macOS,
/// LOCALAPPDATA on Windows.
pub fn cache_dir() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".cache"))
}

/// Config dir: XDG_CONFIG_HOME on Linux, ~/Library/Preferences on macOS,
/// APPDATA on Windows.
pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".config"))
}

/// Data dir: XDG_DATA_HOME on Linux, ~/Library/Application Support on macOS,
/// LOCALAPPDATA on Windows.
pub fn data_dir() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join(".local").join("share"))
}

/// Home directory.
pub fn home_dir() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Return platform name: "windows", "linux", "macos".
pub fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "unknown"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn platform_is_known() {
        assert!(["windows", "linux", "macos"].contains(&platform()));
    }
    #[test]
    fn home_exists() {
        let h = home_dir();
        assert!(h.is_absolute());
    }
}
