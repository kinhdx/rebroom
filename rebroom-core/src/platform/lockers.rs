// SPDX-License-Identifier: GPL-3.0-or-later
//! Files that cannot be deleted right now because a program has them open, and which programs.
//!
//! Finding them: each file is opened for DELETE while sharing everything. That fails with a
//! sharing violation exactly when another handle is open without delete sharing, which is what
//! makes a removal fail. It takes microseconds per file and gets in nobody's way. (Programs that
//! open their files with delete sharing, as browsers do for most of their cache, do not block a
//! removal and are not reported. A running .exe is not caught here either; the running-process
//! check covers that.)
//!
//! Naming them: the Windows Restart Manager, asked only about the few files found, with no
//! administrator rights. One query sometimes stalls for about ten seconds whatever its size, so
//! it runs on its own thread and is given up on after a budget; the caller then says "another
//! program" without a name.
//!
//! Elsewhere this finds nothing: Linux and macOS remove a file that is open without trouble.

use std::path::{Path, PathBuf};
use std::time::Duration;

/// A program holding at least one of the files.
#[derive(Debug, Clone, PartialEq)]
pub struct Holder {
    pub pid: u32,
    /// The name Windows shows for it ("Google Chrome", "Visual Studio Code"...).
    pub name: String,
}

impl Holder {
    pub fn label(&self) -> String {
        format!("{} (PID {})", self.name, self.pid)
    }
}

/// Most files looked at under one path.
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_FILES: usize = 50_000;
/// Most blocked files the Restart Manager is asked about.
#[cfg_attr(not(windows), allow(dead_code))]
const MAX_ASKED: usize = 200;

/// Files under these paths (links are not followed) that cannot be deleted right now.
#[cfg(windows)]
pub fn blocked_files(paths: &[PathBuf]) -> Vec<PathBuf> {
    use std::os::windows::fs::OpenOptionsExt;
    const DELETE: u32 = 0x0001_0000;
    const SHARE_ALL: u32 = 7;
    const SHARING_VIOLATION: i32 = 32;
    const ACCESS_DENIED: i32 = 5;
    let (mut out, mut seen, mut stack) = (Vec::new(), 0usize, paths.to_vec());
    while let Some(p) = stack.pop() {
        let Ok(md) = std::fs::symlink_metadata(&p) else { continue };
        if crate::fsx::is_reparse(&md) {
            continue;
        }
        if md.is_dir() {
            if let Ok(rd) = std::fs::read_dir(&p) {
                stack.extend(rd.flatten().map(|e| e.path()));
            }
            continue;
        }
        seen += 1;
        if seen > MAX_FILES {
            break;
        }
        if let Err(e) = std::fs::OpenOptions::new().access_mode(DELETE).share_mode(SHARE_ALL).open(&p) {
            // access denied: held by the system (ETW logs...) or not ours to delete; either way it stays
            if matches!(e.raw_os_error(), Some(SHARING_VIOLATION) | Some(ACCESS_DENIED)) {
                out.push(p);
            }
        }
    }
    out
}

#[cfg(not(windows))]
pub fn blocked_files(_paths: &[PathBuf]) -> Vec<PathBuf> {
    vec![]
}

/// The programs holding these files open, as far as `budget` allows (possibly none).
#[cfg(windows)]
pub fn who_holds(files: &[PathBuf], budget: Duration) -> Vec<Holder> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<Vec<u16>> = files.iter().take(MAX_ASKED).map(|p| p.as_os_str().encode_wide().chain(Some(0)).collect()).collect();
    if wide.is_empty() {
        return vec![];
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let deadline = std::time::Instant::now() + budget;
    std::thread::spawn(move || {
        let mut found = Vec::new();
        rm::ask(&wide, deadline, &mut found);
        let _ = tx.send(found);
    });
    let mut out: Vec<Holder> = rx.recv_timeout(budget).unwrap_or_default();
    out.retain(|h| h.pid != std::process::id());
    out.sort_by_key(|h| h.pid);
    out.dedup_by_key(|h| h.pid);
    out
}

#[cfg(not(windows))]
pub fn who_holds(_files: &[PathBuf], _budget: Duration) -> Vec<Holder> {
    vec![]
}

#[cfg(windows)]
mod rm {
    use super::Holder;
    use std::time::Instant;
    use windows_sys::Win32::System::RestartManager::*;

    /// One query at a time in the whole program: a stalled query left behind by an earlier
    /// call would otherwise slow down the next one too.
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Asks about `files`. A session fails as a whole when one file is held by a process it may
    /// not inspect (a protected system process), so a failed set is split in two and asked again;
    /// a single file that still fails is left out.
    pub fn ask(files: &[Vec<u16>], deadline: Instant, out: &mut Vec<Holder>) {
        if files.is_empty() || Instant::now() >= deadline {
            return;
        }
        let result = {
            let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
            if Instant::now() >= deadline {
                return;
            }
            query(files)
        };
        match result {
            Ok(found) => out.extend(found),
            Err(_) if files.len() == 1 => {}
            Err(_) => {
                let (a, b) = files.split_at(files.len() / 2);
                ask(a, deadline, out);
                ask(b, deadline, out);
            }
        }
    }

    fn query(files: &[Vec<u16>]) -> Result<Vec<Holder>, u32> {
        struct Session(u32);
        impl Drop for Session {
            fn drop(&mut self) {
                unsafe { RmEndSession(self.0) };
            }
        }
        let mut handle = 0u32;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        let r = unsafe { RmStartSession(&mut handle, 0, key.as_mut_ptr()) };
        if r != 0 {
            return Err(r);
        }
        let session = Session(handle);
        let names: Vec<*const u16> = files.iter().map(|f| f.as_ptr()).collect();
        let r = unsafe { RmRegisterResources(session.0, names.len() as u32, names.as_ptr(), 0, std::ptr::null(), 0, std::ptr::null()) };
        if r != 0 {
            return Err(r);
        }
        // the list can grow between the two calls: ask again with the size it reported
        const ERROR_MORE_DATA: u32 = 234;
        let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();
        for _ in 0..4 {
            let (mut needed, mut n, mut reasons) = (0u32, infos.capacity() as u32, 0u32);
            let buf = if n == 0 { std::ptr::null_mut() } else { infos.as_mut_ptr() };
            match unsafe { RmGetList(session.0, &mut needed, &mut n, buf, &mut reasons) } {
                0 => {
                    unsafe { infos.set_len(n as usize) };
                    return Ok(infos
                        .iter()
                        .map(|i| {
                            let len = i.strAppName.iter().position(|c| *c == 0).unwrap_or(i.strAppName.len());
                            Holder { pid: i.Process.dwProcessId, name: String::from_utf16_lossy(&i.strAppName[..len]) }
                        })
                        .collect());
                }
                ERROR_MORE_DATA => infos = Vec::with_capacity(needed as usize + 4),
                e => return Err(e),
            }
        }
        Err(ERROR_MORE_DATA)
    }
}

/// "Google Chrome (PID 12), Code (PID 34) and 3 more".
pub fn describe(h: &[Holder]) -> String {
    let mut s = h.iter().take(3).map(Holder::label).collect::<Vec<_>>().join(", ");
    if h.len() > 3 {
        s.push_str(&crate::tf!("lockers.and_more", n = h.len() - 3));
    }
    s
}

/// Why files under `p` were left after a removal: "2 files open in Google Chrome (PID 12)",
/// or "2 files in use by another program" when no name came back in time. None when nothing
/// under it is held open.
pub fn why_left(p: &Path) -> Option<String> {
    let blocked = blocked_files(&[p.to_path_buf()]);
    if blocked.is_empty() {
        return None;
    }
    let who = who_holds(&blocked, Duration::from_secs(2));
    Some(if who.is_empty() {
        crate::tf!("lockers.files_in_use", n = blocked.len())
    } else {
        crate::tf!("lockers.files_open_in", n = blocked.len(), who = describe(&who))
    })
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_file_open_without_delete_sharing_is_found_and_its_holder_named() {
        let dir = std::env::temp_dir().join(format!("rebroom-lockers-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        let f = dir.join("sub").join("held.bin");
        std::fs::write(&f, b"x").unwrap();
        std::fs::write(dir.join("free.bin"), b"x").unwrap();
        // another process keeps it open without delete sharing, and says so once it does: PowerShell
        // can take long to start, and probing meanwhile could get in the way of its open
        let mut child = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &format!("$ErrorActionPreference='Stop'; $s=[IO.File]::Open('{}','Open','Read','Read'); 'held'; Start-Sleep 60; $s.Close()", f.display())])
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(child.stdout.take().unwrap()), &mut said).unwrap();
        assert_eq!(said.trim(), "held", "the other process opened the file");
        let blocked = blocked_files(&[dir.clone()]);
        assert_eq!(blocked, vec![f.clone()], "only the held file is found");
        // the Restart Manager sometimes stalls for about ten seconds: give the name time to come
        let (t, mut who) = (std::time::Instant::now() + Duration::from_secs(30), vec![]);
        while !who.iter().any(|h: &Holder| h.pid == child.id()) && std::time::Instant::now() < t {
            who = who_holds(&blocked, Duration::from_secs(12));
        }
        assert!(who.iter().any(|h| h.pid == child.id()), "the holder is named: {who:?}");
        let _ = child.kill();
        let _ = child.wait();
        assert!(blocked_files(&[dir.clone()]).is_empty(), "nothing once the file is closed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_open_with_delete_sharing_does_not_block_its_folder() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = std::env::temp_dir().join(format!("rebroom-lockers-share-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("shared.bin");
        std::fs::write(&f, b"x").unwrap();
        // held open here, the way browsers open most of their cache: sharing read, write and delete
        let handle = std::fs::OpenOptions::new().read(true).share_mode(7).open(&f).unwrap();
        assert!(blocked_files(&[dir.clone()]).is_empty(), "delete sharing does not block");
        assert!(crate::fsx::remove_path(&f).is_ok(), "the file can be removed while open");
        drop(handle);
        assert!(crate::fsx::remove_path(&dir).is_ok());
        assert!(!dir.exists(), "the folder really goes");
    }
}
