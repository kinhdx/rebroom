// SPDX-License-Identifier: GPL-3.0-or-later
//! diskmop-tui — terminal front-end for diskmop-core.

mod card;
mod schedule;
mod ui;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use diskmop_core::{fsx, model::*, scan, t, tf};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let flag = |f: &str| args.iter().any(|a| a == f);
    let home = args.iter().position(|a| a == "--home").and_then(|i| args.get(i + 1)).map(PathBuf::from);
    let lang = args.iter().position(|a| a == "--lang").and_then(|i| args.get(i + 1));
    diskmop_core::i18n::init(lang.map(String::as_str));
    if flag("-V") || flag("--version") {
        println!("diskmop {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if flag("-h") || flag("--help") || flag("help") {
        println!(
            "{}",
            tf!("cli.sweep_clears_temporary_regenerable_data", version = env!("CARGO_PKG_VERSION"))
        );
        println!("{}", t!("cli.sweep_full_screen_interface_scanning"));
        println!("{}", t!("cli.sweep_scan_text_report_deletes"));
        println!("{}", t!("cli.sweep_clean_uv_cache_npm"));
        println!("{}", t!("cli.without_yes_only_prints_plan"));
        println!("{}", t!("cli.personal_data_view_only_allow"));
        println!("{}", t!("cli.no_cache_ignore_scan_cache"));
        println!("{}", t!("cli.lang_en_vi_interface_language"));
        println!("{}", t!("cli.undo"));
        println!("{}", t!("cli.schedule"));
        println!("{}", t!("cli.card"));
        println!("{}", t!("cli.no_mouse"));
        return;
    }
    if args.first().map(|a| a == "undo").unwrap_or(false) {
        undo(&Ctx::new(home.clone()), flag("--yes"));
        return;
    }
    let min_gb = args.iter().position(|a| a == "--min-gb").and_then(|i| args.get(i + 1)).and_then(|n| n.parse().ok()).unwrap_or(schedule::DEFAULT_MIN_GB);
    if args.first().map(|a| a == "schedule").unwrap_or(false) {
        schedule::schedule(&Ctx::new(home.clone()), args.get(1).map(String::as_str), flag("--daily"), min_gb);
        return;
    }
    if flag("--no-cache") {
        diskmop_core::scan_cache::disable();
    }
    let ctx = Arc::new(Ctx::new(home.clone()));
    let sh = Arc::new(Shared::default());
    scan::start(ctx.clone(), sh.clone());

    if flag("--render-test") {
        while !sh.all_done() {
            std::thread::sleep(Duration::from_millis(100));
        }
        for (w, h) in [(80u16, 24u16), (120, 30)] {
            if let Err(e) = ui::render_selftest(ctx.clone(), sh.clone(), w, h) {
                eprintln!("{}", tf!("cli.render_error", e = e));
                std::process::exit(1);
            }
        }
        return;
    }
    if args.first().map(|a| a == "clean").unwrap_or(false) {
        sh.drop_logins.store(flag("--drop-logins"), Ordering::Relaxed);
        sh.allow_personal.store(flag("--allow-personal"), Ordering::Relaxed);
        let filters: Vec<String> = args.get(1).map(|s| s.split(',').map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
        if filters.is_empty() {
            eprintln!("{}", t!("cli.give_list_item_names_e"));
            std::process::exit(2);
        }
        clean(&ctx, &sh, &filters, flag("--yes"), flag("--card"));
        return;
    }
    if args.first().map(|a| a == "notify").unwrap_or(false) {
        while !sh.all_done() {
            std::thread::sleep(Duration::from_millis(100));
        }
        schedule::notify(&ctx, &sh, min_gb);
        return;
    }
    if args.first().map(|a| a == "scan").unwrap_or(false) {
        if flag("--card") {
            scan_card(&sh);
            return;
        }
        report(&ctx, &sh, flag("--auto-delete"), flag("--include-keepers"));
        return;
    }
    let mut term = ratatui::init();
    let mouse = !flag("--no-mouse");
    if mouse {
        use ratatui::crossterm::event::DisableMouseCapture;
        let _ = ratatui::crossterm::execute!(std::io::stdout(), ratatui::crossterm::event::EnableMouseCapture);
        // a panic must also hand the mouse back to the terminal
        let restore = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = ratatui::crossterm::execute!(std::io::stdout(), DisableMouseCapture);
            restore(info);
        }));
    }
    let res = ui::App::new(ctx, sh).run(&mut term);
    if mouse {
        let _ = ratatui::crossterm::execute!(std::io::stdout(), ratatui::crossterm::event::DisableMouseCapture);
    }
    ratatui::restore();
    if let Err(e) = res {
        eprintln!("{}", tf!("cli.ui_error", e = e));
    }
}

/// `diskmop undo [--yes]`: shows the last cleanup of this profile; with --yes puts back what went to
/// the Recycle Bin / Trash. Nothing else can be undone, and the listing says so.
fn undo(ctx: &Ctx, yes: bool) {
    let entries = diskmop_core::undo::last_session(ctx);
    if entries.is_empty() {
        println!("{}", t!("undo.nothing"));
        return;
    }
    use diskmop_core::undo::Kind;
    let of = |k: &Kind| entries.iter().filter(|e| &e.kind == k).collect::<Vec<_>>();
    let (trash, gone) = (of(&Kind::Trash), of(&Kind::Delete));
    let other: Vec<_> = entries.iter().filter(|e| matches!(e.kind, Kind::Other(_))).collect();
    let size = |v: &[&diskmop_core::undo::Entry]| fsx::human(v.iter().map(|e| e.bytes).sum());
    println!("{}", tf!("undo.header", when = diskmop_core::undo::when(entries[0].session), restorable = trash.len(), size = size(&trash), permanent = gone.len() + other.len()));
    let bin = card::bin_name();
    let rel = |w: &str| scan::rel(ctx, std::path::Path::new(w));
    if !trash.is_empty() {
        println!("\n{}", tf!("undo.restorable_title", bin = bin));
        for e in &trash {
            println!("  {:>9}  {}", fsx::human(e.bytes), rel(&e.what));
        }
    }
    if !gone.is_empty() {
        println!("\n{}", t!("undo.permanent_title"));
        for e in gone.iter().take(15) {
            println!("  {:>9}  {}", fsx::human(e.bytes), rel(&e.what));
        }
        if gone.len() > 15 {
            println!("  {}", tf!("undo.more", n = gone.len() - 15));
        }
    }
    if !other.is_empty() {
        println!("\n{}", t!("undo.other_title"));
        for e in &other {
            println!("  {:>9}  {}", fsx::human(e.bytes), e.what);
        }
    }
    if trash.is_empty() {
        return;
    }
    if !yes {
        println!("\n{}", tf!("undo.add_yes", n = trash.len()));
        return;
    }
    println!();
    let mut ok = 0;
    for e in &trash {
        match diskmop_core::undo::restore(ctx, e) {
            Ok(()) => {
                ok += 1;
                println!("  OK    {}", rel(&e.what));
            }
            Err(x) => println!("  FAIL  {}  {x}", rel(&e.what)),
        }
    }
    fsx::log_line(&ctx.logdir, &format!("UNDO restored {ok} of {} items", trash.len()));
    println!("{}", tf!("undo.restored", n = ok, total = trash.len()));
}

/// `diskmop scan --card`: what can be freed, per category, as a card to share.
fn scan_card(sh: &Arc<Shared>) {
    while !sh.all_done() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let items = sh.items.lock().unwrap().clone();
    let rows: Vec<(&str, u64)> = Cat::ALL.iter().filter(|c| **c != Cat::Ram).map(|c| (c.name(), card::reclaimable(&items, *c))).collect();
    let total: u64 = rows.iter().map(|(_, b)| b).sum();
    let view: u64 = items.iter().filter(|i| i.action == Action::Review).map(|i| i.bytes).sum();
    let mut notes = vec![t!("card.safe_defaults").to_string()];
    if view > 0 {
        notes.push(tf!("card.view_only", size = fsx::human(view)));
    }
    println!("{}", card::render(&tf!("card.can_be_freed", size = fsx::human(total)), &rows, &notes));
}

fn report(ctx: &Arc<Ctx>, sh: &Arc<Shared>, auto_delete: bool, keepers: bool) {
    while !sh.all_done() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let items = sh.items.lock().unwrap().clone();
    println!(
        "{}",
        tf!("cli.scan_finished_s_cache_folders", secs = format!("{:.1}", sh.elapsed_ms.load(Ordering::Relaxed) as f64 / 1000.0), reused = sh.cache_hits.load(Ordering::Relaxed), read = sh.cache_misses.load(Ordering::Relaxed))
    );
    let frees_disk = |i: &Item| i.action.actionable() && !i.keeper && !matches!(i.action, Action::Kill | Action::WslShutdown);
    let w = label_width(items.iter());
    for c in Cat::ALL {
        let mut v: Vec<_> = items.iter().filter(|i| i.cat == c).collect();
        v.sort_by_key(|i| std::cmp::Reverse(i.bytes));
        let total: u64 = v.iter().filter(|i| frees_disk(i)).map(|i| i.bytes).sum();
        let scanned = sh.files[c as usize].load(Ordering::Relaxed);
        println!("\n== {}", tf!("cli.items_can_freed_files_scanned", category = c.name(), count = v.len(), size = fsx::human(total), scanned = scanned));
        for i in v.iter().take(if c == Cat::Dupes { 20 } else { 15 }) {
            println!("  {:>9}  {:<w$} {:<42} {}", fsx::human(i.bytes), i.action.label(), i.title, i.detail);
        }
    }
    // One number for the whole disk (RAM is memory, not disk space) and where most of it is.
    let mut disk: Vec<_> = items.iter().filter(|i| i.cat != Cat::Ram && frees_disk(i)).collect();
    disk.sort_by_key(|i| std::cmp::Reverse(i.bytes));
    println!("\n== {}", tf!("cli.total_can_be_freed", size = fsx::human(disk.iter().map(|i| i.bytes).sum()), count = disk.len()));
    if !disk.is_empty() {
        let list = disk.iter().take(3).map(|i| format!("{} {}", i.title, fsx::human(i.bytes))).collect::<Vec<_>>().join(" · ");
        println!("   {}", tf!("cli.largest", list = list));
    }
    if !auto_delete {
        return;
    }
    if !ctx.test {
        eprintln!("{}", t!("cli.auto_delete_only_works_together"));
        std::process::exit(2);
    }
    {
        let mut all = sh.items.lock().unwrap();
        for i in all.iter_mut() {
            i.selected = matches!(i.action, Action::Delete | Action::Trash) && (keepers || !i.keeper) && (!keepers || i.cat == Cat::Dupes);
        }
    }
    let sel: Vec<_> = items.into_iter().filter(|i| matches!(i.action, Action::Delete | Action::Trash) && (keepers || !i.keeper) && (!keepers || i.cat == Cat::Dupes)).collect();
    println!("\n== {}", tf!("cli.auto_cleaning_items_test_mode", count = sel.len()));
    diskmop_core::actions::run(ctx.clone(), sh.clone(), sel);
    std::thread::sleep(Duration::from_millis(50));
    while sh.del_running.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
    for (id, st) in sh.del_results.lock().unwrap().iter() {
        let it = &sh.items.lock().unwrap()[*id];
        match st {
            Status::Done(b) => {
                println!("  OK    {:<40} {}", it.title, fsx::human(*b));
                print_kept(sh, *id);
            }
            Status::Failed(e) => println!("  FAIL  {:<40} {}", it.title, e),
            Status::Pending => {}
        }
    }
}

/// Width of the action column: the longest label among the rows, so that long ones
/// ("remove LM Studio model") do not push the name column out of line.
fn label_width<'a>(items: impl Iterator<Item = &'a Item>) -> usize {
    items.map(|i| i.action.label().chars().count()).max().unwrap_or(0)
}

/// The line under an item that was done only in part: what was left and why.
fn print_kept(sh: &Shared, id: usize) {
    if let Some((_, why)) = sh.del_kept.lock().unwrap().iter().find(|(i, _)| *i == id) {
        println!("        {}", tf!("cli.kept_part", why = why));
    }
}

fn clean(ctx: &Arc<Ctx>, sh: &Arc<Shared>, filters: &[String], yes: bool, show_card: bool) {
    while !sh.all_done() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let allow_personal = sh.allow_personal.load(Ordering::Relaxed);
    let sel: Vec<_> = {
        let mut all = sh.items.lock().unwrap();
        for i in all.iter_mut() {
            let t = i.title.to_lowercase();
            i.selected = filters.iter().any(|f| t.contains(f.as_str()))
                // disk cleanup only (same rule as the TUI's select-all): no process killing
                && i.action.actionable()
                && !matches!(i.action, Action::Kill | Action::WslShutdown)
                && !i.keeper
                && !i.caution
                && (!i.personal || allow_personal);
        }
        all.iter().filter(|i| i.selected).cloned().collect()
    };
    if sel.is_empty() {
        println!("{}", t!("cli.no_item_matches"));
        return;
    }
    let keep = !sh.drop_logins.load(Ordering::Relaxed);
    if yes {
        println!("{}", tf!("cli.cleaning_items", count = sel.len()));
    } else {
        println!("{}", tf!("cli.would_clean_add_yes_do", count = sel.len()));
    }
    let w = label_width(sel.iter());
    for i in &sel {
        println!("  {:>9}  {:<w$} {:<42} {}", fsx::human(i.bytes), i.action.label(), i.title, i.detail);
    }
    println!(
        "{}",
        if keep {
            t!("cli.keeping_logins_sessions_saved_passwords")
        } else {
            t!("cli.not_keeping_logins_sessions_you")
        }
    );
    if !yes {
        return;
    }
    diskmop_core::actions::run(ctx.clone(), sh.clone(), sel);
    std::thread::sleep(Duration::from_millis(50));
    while sh.del_running.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut total = 0;
    let (mut per_cat, mut restorable) = ([0u64; NCAT], 0usize);
    for (id, st) in sh.del_results.lock().unwrap().iter() {
        let it = &sh.items.lock().unwrap()[*id];
        match st {
            Status::Done(b) => {
                total += b;
                per_cat[it.cat as usize] += b;
                restorable += (it.action == Action::Trash) as usize;
                println!("  OK    {:<42} {}", it.title, fsx::human(*b));
                print_kept(sh, *id);
            }
            Status::Failed(e) => println!("  FAIL  {:<42} {}", it.title, e),
            Status::Pending => {}
        }
    }
    let kept = sh.kept_logins.load(Ordering::Relaxed);
    let log = fsx::log_path(&ctx.logdir);
    println!(
        "{}",
        tf!("cli.freed_kept_login_session_entries", size = fsx::human(total), kept = kept, path = log.display())
    );
    if show_card {
        let rows: Vec<(&str, u64)> = Cat::ALL.iter().filter(|c| **c != Cat::Ram).map(|c| (c.name(), per_cat[*c as usize])).collect();
        let mut notes = vec![if sh.drop_logins.load(Ordering::Relaxed) { t!("card.logins_not_kept").to_string() } else { tf!("card.logins_kept_n", n = kept) }];
        if restorable > 0 {
            notes.push(tf!("card.restorable", n = restorable, bin = card::bin_name()));
        }
        println!("\n{}", card::render(&tf!("card.freed", size = fsx::human(total)), &rows, &notes));
    }
}
