// SPDX-License-Identifier: GPL-3.0-or-later
//! Shareable summary card (`--card`): a small framed block of text, made to be screenshotted.

use ratatui::text::Line;
use rebroom_core::fsx::human;
use rebroom_core::model::{Cat, Item};
use std::path::Path;
use rebroom_core::{t, tf};

/// Display width of a string (wide characters count twice).
fn width(s: &str) -> usize {
    Line::from(s).width()
}

/// Bytes a category frees on the disk of `home`: the same rule as the scan report (no keepers, no
/// process ending, nothing on another drive).
pub fn reclaimable(items: &[Item], c: Cat, home: &Path) -> u64 {
    items
        .iter()
        .filter(|i| i.cat == c && i.frees_disk() && i.other_drive(home).is_none())
        .map(|i| i.bytes)
        .sum()
}

/// Name of the bin files go to on this platform.
pub fn bin_name() -> &'static str {
    if cfg!(windows) {
        t!("scan.recycle_bin")
    } else {
        t!("scan.trash")
    }
}

/// `title`, one row per category with a size bar, then the notes and the tagline, in a rounded frame.
pub fn render(title: &str, rows: &[(&str, u64)], notes: &[String]) -> String {
    let rows: Vec<&(&str, u64)> = rows.iter().filter(|(_, b)| *b > 0).collect();
    let name_w = rows.iter().map(|(n, _)| width(n)).max().unwrap_or(0);
    let max = rows.iter().map(|(_, b)| *b).max().unwrap_or(1).max(1);
    let mut lines = vec![title.to_string(), String::new()];
    for (name, bytes) in &rows {
        let n = ((*bytes as f64 / max as f64) * 12.0).round().max(1.0) as usize;
        let pad = name_w - width(name);
        lines.push(format!("{name}{}  {:>9}  {}{}", " ".repeat(pad), human(*bytes), "▰".repeat(n), "▱".repeat(12 - n)));
    }
    if !rows.is_empty() {
        lines.push(String::new());
    }
    lines.extend(notes.iter().cloned());
    lines.push(tf!("card.tagline", version = env!("CARGO_PKG_VERSION")));
    let inner = lines.iter().map(|l| width(l)).max().unwrap_or(0);
    let mut out = format!("╭{}╮\n", "─".repeat(inner + 4));
    for l in &lines {
        out += &format!("│  {l}{}  │\n", " ".repeat(inner - width(l)));
    }
    out += &format!("╰{}╯", "─".repeat(inner + 4));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_lines_are_all_the_same_width() {
        let c = render("rebroom · 3 GB", &[("Dev projects", 2 << 30), ("Cache AI", 1 << 30), ("RAM", 0)], &["✓ đăng nhập được giữ".into()]);
        let widths: Vec<usize> = c.lines().map(width).collect();
        assert!(widths.iter().all(|w| *w == widths[0]), "{c}");
        assert!(!c.contains("RAM"), "empty rows are left out");
    }
}
