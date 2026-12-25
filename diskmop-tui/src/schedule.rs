// SPDX-License-Identifier: GPL-3.0-or-later
//! Scheduled check that only notifies: `diskmop schedule on|off|status` manages a Task Scheduler
//! task that runs `diskmop notify`. That command scans, and when enough can be freed (or the disk is
//! low) shows a Windows notification. It never removes anything; the user opens diskmop to clean.

use std::path::{Path, PathBuf};
use std::process::Command;
use diskmop_core::{fsx, model::*, t, tf};

const GB: u64 = 1 << 30;
pub const DEFAULT_MIN_GB: u64 = 5;
/// When the disk is low, notify from this much on, whatever the threshold.
const LOW_DISK_MIN: u64 = GB;

/// The real profile and a `--home` test tree get different tasks, so a test never replaces (or
/// removes) the user's own schedule.
fn task_name(ctx: &Ctx) -> &'static str {
    if ctx.test {
        "diskmop notify (test)"
    } else {
        "diskmop notify"
    }
}

fn last_file(ctx: &Ctx) -> PathBuf {
    ctx.logdir.join("notify-last.txt")
}

/// `diskmop notify`: scan, decide, notify. Returns what it found so the CLI can print it.
pub fn notify(ctx: &Ctx, sh: &Shared, min_gb: u64) {
    let items = sh.items.lock().unwrap().clone();
    let total: u64 = Cat::ALL.iter().filter(|c| **c != Cat::Ram).map(|c| crate::card::reclaimable(&items, *c)).sum();
    let (free, size) = fsx::disk_free(&ctx.home);
    let low = crate::ui::level(free, size, true) == crate::ui::Level::Low;
    // a low disk lowers the bar, but a few MB are still not worth a notification
    let due = total >= min_gb.saturating_mul(GB) || (low && total >= LOW_DISK_MIN);
    let body = if low {
        tf!("notify.body_low", size = fsx::human(total), free = fsx::human(free))
    } else {
        t!("notify.body").to_string()
    };
    let shown = if due { toast(&tf!("notify.title", size = fsx::human(total)), &body) } else { Ok(()) };
    let line = format!(
        "NOTIFY can free {} | disk free {} | threshold {} GB | {}",
        fsx::human(total),
        fsx::human(free),
        min_gb,
        match (&shown, due) {
            (_, false) => "below threshold, no notification".to_string(),
            (Ok(()), true) => "notified".to_string(),
            (Err(e), true) => format!("notification failed: {e}"),
        }
    );
    fsx::log_line(&ctx.logdir, &line);
    let _ = std::fs::create_dir_all(&ctx.logdir);
    let _ = std::fs::write(last_file(ctx), format!("{}\t{}\t{}\t{}", diskmop_core::undo::now(), total, due as u8, shown.is_ok() as u8));
    println!("{}", if due { body } else { tf!("notify.below", size = fsx::human(total), min = min_gb) });
    if let Err(e) = shown {
        eprintln!("{}", tf!("notify.failed", e = e));
        std::process::exit(1); // so Task Scheduler shows the run as failed
    }
}

/// Windows toast through PowerShell's own app id (no extra dependency). The text travels in
/// environment variables and is XML-escaped by PowerShell, so nothing in it can break the script.
#[cfg(windows)]
fn toast(title: &str, body: &str) -> Result<(), String> {
    const SCRIPT: &str = r#"$null=[Windows.UI.Notifications.ToastNotificationManager,Windows.UI.Notifications,ContentType=WindowsRuntime]
$null=[Windows.Data.Xml.Dom.XmlDocument,Windows.Data.Xml.Dom.XmlDocument,ContentType=WindowsRuntime]
$e=[Security.SecurityElement]
$d=New-Object Windows.Data.Xml.Dom.XmlDocument
$d.LoadXml("<toast><visual><binding template='ToastGeneric'><text>$($e::Escape($env:DISKMOP_TOAST_TITLE))</text><text>$($e::Escape($env:DISKMOP_TOAST_BODY))</text></binding></visual></toast>")
$app='{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe'
[Windows.UI.Notifications.ToastNotificationManager]::CreateToastNotifier($app).Show([Windows.UI.Notifications.ToastNotification]::new($d))"#;
    let utf16: Vec<u8> = SCRIPT.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
    let out = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &base64(&utf16)])
        .env("DISKMOP_TOAST_TITLE", title)
        .env("DISKMOP_TOAST_BODY", body)
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).split_whitespace().take(30).collect::<Vec<_>>().join(" "))
    }
}

/// Elsewhere: `notify-send` when the desktop has it.
#[cfg(not(windows))]
fn toast(title: &str, body: &str) -> Result<(), String> {
    match Command::new("notify-send").args(["--app-name=diskmop", title, body]).status() {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("notify-send exited {:?}", s.code())),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(windows)]
fn base64(b: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// `diskmop schedule on|off|status`.
pub fn schedule(ctx: &Ctx, sub: Option<&str>, daily: bool, min_gb: u64) {
    if !cfg!(windows) {
        eprintln!("{}", t!("schedule.windows_only"));
        std::process::exit(1);
    }
    match sub {
        Some("on") => match create(ctx, daily, min_gb) {
            Ok(()) => println!("{}", tf!("schedule.on", when = when_text(daily), min = min_gb)),
            Err(e) => {
                eprintln!("{}", tf!("schedule.failed", e = e));
                std::process::exit(1);
            }
        },
        Some("off") => {
            let ok = Command::new("schtasks").args(["/Delete", "/TN", task_name(ctx), "/F"]).output().map(|o| o.status.success()).unwrap_or(false);
            println!("{}", if ok { t!("schedule.off") } else { t!("schedule.was_off") });
        }
        Some("status") => status(ctx),
        _ => {
            eprintln!("{}", t!("schedule.usage"));
            std::process::exit(2);
        }
    }
}

fn when_text(daily: bool) -> String {
    if daily { t!("schedule.daily").to_string() } else { t!("schedule.weekly").to_string() }
}

/// The task: as the signed-in user, only while signed in (a notification needs a desktop), at
/// 10:00, caught up after a missed start, allowed on battery, stopped after an hour. `conhost
/// --headless` runs the console program without flashing a window.
fn create(ctx: &Ctx, daily: bool, min_gb: u64) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut args = format!("--headless \"{}\" notify --min-gb {min_gb} --lang {}", exe.display(), lang_code());
    if ctx.test {
        args.push_str(&format!(" --home \"{}\"", ctx.home.display()));
    }
    let trigger = if daily {
        "<ScheduleByDay><DaysInterval>1</DaysInterval></ScheduleByDay>"
    } else {
        "<ScheduleByWeek><WeeksInterval>1</WeeksInterval><DaysOfWeek><Monday /></DaysOfWeek></ScheduleByWeek>"
    };
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>diskmop: scan and notify when space can be freed. Never deletes anything.</Description></RegistrationInfo>
  <Triggers><CalendarTrigger><StartBoundary>2026-01-05T10:00:00</StartBoundary><Enabled>true</Enabled>{trigger}</CalendarTrigger></Triggers>
  <Principals><Principal id="Author"><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <ExecutionTimeLimit>PT1H</ExecutionTimeLimit>
    <Priority>7</Priority>
  </Settings>
  <Actions Context="Author"><Exec><Command>{}</Command><Arguments>{}</Arguments></Exec></Actions>
</Task>
"#,
        xml_escape(&conhost().to_string_lossy()),
        xml_escape(&args)
    );
    let file = std::env::temp_dir().join(format!("diskmop-task-{}.xml", std::process::id()));
    let mut bytes = vec![0xFF, 0xFE];
    bytes.extend(xml.encode_utf16().flat_map(|u| u.to_le_bytes()));
    std::fs::write(&file, bytes).map_err(|e| e.to_string())?;
    let out = Command::new("schtasks").args(["/Create", "/TN", task_name(ctx), "/XML"]).arg(&file).arg("/F").output();
    let _ = std::fs::remove_file(&file);
    let out = out.map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

fn conhost() -> PathBuf {
    let root = std::env::var_os("SystemRoot").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("C:\\Windows"));
    root.join("System32").join("conhost.exe")
}

fn lang_code() -> &'static str {
    if diskmop_core::i18n::current() == diskmop_core::i18n::Lang::Vi {
        "vi"
    } else {
        "en"
    }
}

/// On or off, when, threshold, and the last check. Read from the task's own XML (the text output
/// of `schtasks` is translated, the XML is not).
fn status(ctx: &Ctx) {
    let out = Command::new("schtasks").args(["/Query", "/TN", task_name(ctx), "/XML"]).output();
    let xml = match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).to_string(),
        _ => {
            println!("{}", t!("schedule.status_off"));
            return;
        }
    };
    let daily = xml.contains("<ScheduleByDay>");
    let min = xml.split("--min-gb ").nth(1).and_then(|r| r.split_whitespace().next()).and_then(|n| n.parse().ok()).unwrap_or(DEFAULT_MIN_GB);
    let enabled = !xml.contains("<Enabled>false</Enabled>");
    println!("{}", tf!("schedule.status_on", when = when_text(daily), min = min));
    if !enabled {
        println!("{}", t!("schedule.disabled"));
    }
    match last_check(&last_file(ctx)) {
        Some((at, bytes, notified)) => println!(
            "{}",
            tf!("schedule.last", when = diskmop_core::undo::when(at), size = fsx::human(bytes), result = if notified { t!("schedule.notified") } else { t!("schedule.quiet") })
        ),
        None => println!("{}", t!("schedule.never_ran")),
    }
}

fn last_check(p: &Path) -> Option<(u64, u64, bool)> {
    let s = std::fs::read_to_string(p).ok()?;
    let f: Vec<&str> = s.trim().split('\t').collect();
    Some((f.first()?.parse().ok()?, f.get(1)?.parse().ok()?, *f.get(2)? == "1"))
}

#[cfg(all(test, windows))]
mod tests {
    #[test]
    fn base64_matches_known_values() {
        assert_eq!(super::base64(b""), "");
        assert_eq!(super::base64(b"f"), "Zg==");
        assert_eq!(super::base64(b"fo"), "Zm8=");
        assert_eq!(super::base64(b"foo"), "Zm9v");
        assert_eq!(super::base64(b"foobar"), "Zm9vYmFy");
    }
}
