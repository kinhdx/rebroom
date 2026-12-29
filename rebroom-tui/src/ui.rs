// SPDX-License-Identifier: GPL-3.0-or-later
//! Full-screen terminal UI (ratatui): category sidebar, one list panel, contextual key hints, confirm before acting.

use rebroom_core::fsx::{self, age_days, human};
use rebroom_core::model::{Action, Cat, Ctx, Item, Shared, Status, NCAT};
use rebroom_core::{t, tf};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Flex, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Cell, Clear, Gauge, Padding, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

const SPIN: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

enum Modal {
    None,
    Help,
    Confirm(Vec<usize>, Vec<Line<'static>>),
    /// Leaving a safe default: Y confirms, anything else keeps the default.
    Ask(Opt, Vec<Line<'static>>),
    Running,
    Result(Vec<Line<'static>>),
    Msg(String),
}

#[derive(Clone, Copy)]
enum Opt {
    DropLogins,
    AllowPersonal,
}

pub struct App {
    ctx: Arc<Ctx>,
    sh: Arc<Shared>,
    tab: usize, // index into Cat::ALL
    state: [TableState; NCAT],
    modal: Modal,
    disk: (u64, u64),
    ram: (u64, u64),
    sys: sysinfo::System,
    last_refresh: Instant,
    t0: Instant,
    /// Where the category lines and the list rows were drawn last, for mouse clicks.
    side: Rect,
    /// Lines per category in the sidebar: 2, or 1 when the terminal is short.
    side_step: u16,
    table: Rect,
}

impl App {
    pub fn new(ctx: Arc<Ctx>, sh: Arc<Shared>) -> App {
        let mut a = App {
            ctx,
            sh,
            tab: 0,
            state: Default::default(),
            modal: Modal::None,
            disk: (0, 0),
            ram: (0, 0),
            sys: sysinfo::System::new(),
            last_refresh: Instant::now() - Duration::from_secs(10),
            t0: Instant::now(),
            side: Rect::default(),
            side_step: 2,
            table: Rect::default(),
        };
        a.refresh_stats();
        a
    }

    fn refresh_stats(&mut self) {
        if self.last_refresh.elapsed() < Duration::from_secs(2) {
            return;
        }
        self.last_refresh = Instant::now();
        self.disk = fsx::disk_free(&self.ctx.home);
        self.sys.refresh_memory();
        self.ram = (self.sys.available_memory(), self.sys.total_memory());
    }

    /// The whole-disk walk starts when its category is opened, after the normal scan: both at once
    /// would only slow each other down.
    fn start_disk_walk(&self) {
        if self.cat() == Cat::Disk && self.sh.all_done() {
            rebroom_core::disk_map::start(self.ctx.clone(), self.sh.clone());
        }
    }

    fn disk_walk_running(&self) -> bool {
        self.sh.disk_started.load(Ordering::Acquire) && !self.sh.done[Cat::Disk as usize].load(Ordering::Acquire)
    }

    fn cat(&self) -> Cat {
        Cat::ALL[self.tab]
    }

    /// Visible rows of a category (ids into Shared.items), sorted for display.
    fn rows(items: &[Item], c: Cat) -> Vec<usize> {
        let mut v: Vec<usize> = items.iter().filter(|i| i.cat == c && !matches!(i.status, Status::Done(_))).map(|i| i.id).collect();
        if c == Cat::Dupes {
            v.sort_by_key(|&i| (items[i].group, !items[i].keeper));
        } else {
            v.sort_by_key(|&i| (items[i].action == Action::Review, std::cmp::Reverse(items[i].bytes)));
        }
        v
    }

    pub fn run(mut self, term: &mut DefaultTerminal) -> std::io::Result<()> {
        loop {
            self.refresh_stats();
            self.start_disk_walk();
            if matches!(self.modal, Modal::Running) && !self.sh.del_running.load(Ordering::Relaxed) {
                self.modal = Modal::Result(self.apply_results());
                self.last_refresh = Instant::now() - Duration::from_secs(10);
            }
            term.draw(|f| self.draw(f))?;
            if !event::poll(Duration::from_millis(120))? {
                continue;
            }
            match event::read()? {
                Event::Key(k) if k.kind == KeyEventKind::Press => {
                    if self.on_key(k.code) {
                        return Ok(());
                    }
                }
                Event::Mouse(m) => self.on_mouse(m),
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------ input

    fn on_key(&mut self, code: KeyCode) -> bool {
        match &self.modal {
            Modal::Running => return false,
            Modal::Ask(opt, _) => {
                if matches!(code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    match opt {
                        Opt::DropLogins => self.sh.drop_logins.store(true, Ordering::Relaxed),
                        Opt::AllowPersonal => self.sh.allow_personal.store(true, Ordering::Relaxed),
                    }
                }
                self.modal = Modal::None;
                return false;
            }
            Modal::Confirm(_, _) if matches!(code, KeyCode::Char('l') | KeyCode::Char('L')) => {
                // toggle right inside the confirm dialog, then show it again with the new choice
                let v = self.sh.drop_logins.load(Ordering::Relaxed);
                self.sh.drop_logins.store(!v, Ordering::Relaxed);
                self.confirm();
                return false;
            }
            Modal::Confirm(ids, _) => {
                if matches!(code, KeyCode::Char('y') | KeyCode::Char('Y')) {
                    let items = self.sh.items.lock().unwrap();
                    let sel: Vec<Item> = ids.iter().map(|&i| items[i].clone()).collect();
                    drop(items);
                    rebroom_core::actions::run(self.ctx.clone(), self.sh.clone(), sel);
                    self.modal = Modal::Running;
                } else {
                    self.modal = Modal::None;
                }
                return false;
            }
            Modal::Help | Modal::Result(_) | Modal::Msg(_) => {
                self.modal = Modal::None;
                return false;
            }
            Modal::None => {}
        }
        let n = self.rows_len();
        let st = &mut self.state[self.tab];
        let cur = st.selected().unwrap_or(0);
        match code {
            KeyCode::Char('q') | KeyCode::Esc => return true,
            KeyCode::Char('?') | KeyCode::F(1) => self.modal = Modal::Help,
            KeyCode::Tab | KeyCode::Right => self.tab = (self.tab + 1) % NCAT,
            KeyCode::BackTab | KeyCode::Left => self.tab = (self.tab + NCAT - 1) % NCAT,
            KeyCode::Char(c @ '1'..='7') => self.tab = c as usize - '1' as usize,
            KeyCode::Down | KeyCode::Char('j') => st.select(Some((cur + 1).min(n.saturating_sub(1)))),
            KeyCode::Up | KeyCode::Char('k') => st.select(Some(cur.saturating_sub(1))),
            KeyCode::PageDown => st.select(Some((cur + 15).min(n.saturating_sub(1)))),
            KeyCode::PageUp => st.select(Some(cur.saturating_sub(15))),
            KeyCode::Home => st.select(Some(0)),
            KeyCode::End => st.select(Some(n.saturating_sub(1))),
            KeyCode::Char(' ') | KeyCode::Enter => self.toggle(cur, true),
            KeyCode::Char('a') => self.select_bulk(false),
            KeyCode::Char('o') => self.select_bulk(true),
            KeyCode::Char('n') => self.clear_tab(),
            KeyCode::Char('d') | KeyCode::Delete => self.confirm(),
            KeyCode::Char('r') => self.rescan(),
            KeyCode::Char('l') | KeyCode::Char('L') => self.toggle_opt(Opt::DropLogins),
            KeyCode::Char('p') | KeyCode::Char('P') => self.toggle_opt(Opt::AllowPersonal),
            _ => {}
        }
        false
    }

    /// Mouse: click a category or a row, click the mark to tick, wheel to move. It never decides
    /// anything: the clean and safe-default dialogs only answer to the keyboard, so a stray or
    /// double click cannot confirm them.
    fn on_mouse(&mut self, m: MouseEvent) {
        let click = matches!(m.kind, MouseEventKind::Down(MouseButton::Left));
        match self.modal {
            Modal::Confirm(..) | Modal::Ask(..) | Modal::Running => return,
            Modal::Help | Modal::Result(_) | Modal::Msg(_) => {
                if click {
                    self.modal = Modal::None;
                }
                return;
            }
            Modal::None => {}
        }
        let pos = Position::new(m.column, m.row);
        match m.kind {
            MouseEventKind::ScrollDown => {
                self.on_key(KeyCode::Down);
            }
            MouseEventKind::ScrollUp => {
                self.on_key(KeyCode::Up);
            }
            // each category takes its line plus, when there is room, a blank line
            _ if click && self.side.contains(pos) => {
                let (dy, step) = ((m.row - self.side.y) as usize, self.side_step as usize);
                if dy % step == 0 && dy / step < NCAT {
                    self.tab = dy / step;
                }
            }
            _ if click && self.table.contains(pos) => {
                let row = self.state[self.tab].offset() + (m.row - self.table.y) as usize;
                if row >= self.rows_len() {
                    return;
                }
                self.state[self.tab].select(Some(row));
                // the highlight bar and the mark column tick; the rest of the row only moves the cursor
                if m.column < self.table.x + 4 {
                    self.toggle(row, false);
                }
            }
            _ => {}
        }
    }

    /// Going back to the safe default is immediate; leaving it asks first.
    fn toggle_opt(&mut self, o: Opt) {
        let flag = match o {
            Opt::DropLogins => &self.sh.drop_logins,
            Opt::AllowPersonal => &self.sh.allow_personal,
        };
        if flag.load(Ordering::Relaxed) {
            flag.store(false, Ordering::Relaxed);
            if matches!(o, Opt::AllowPersonal) {
                for it in self.sh.items.lock().unwrap().iter_mut().filter(|i| i.personal) {
                    it.selected = false;
                }
            }
            return;
        }
        let lines = match o {
            Opt::DropLogins => vec![
                Line::from(t!("ui.when_cleaning_caches_temp_files")).bold(),
                Line::from(""),
                Line::from(t!("ui.cookies_login_sessions_saved_passwords")).fg(theme::TEXT2),
                Line::from(t!("ui.login_tokens_command_line_tools")).fg(theme::TEXT2),
                Line::from(""),
                Line::from(t!("ui.if_you_stop_keeping_them")).fg(theme::DANGER),
                Line::from(""),
                actions_line(("Y", t!("ui.stop_keeping"), theme::DANGER), ("Esc", t!("ui.keep_them_recommended"))),
            ],
            Opt::AllowPersonal => vec![
                Line::from(t!("ui.claude_code_conversations_checkpoints_older")).bold(),
                Line::from(""),
                Line::from(t!("ui.once_they_can_selected_cleaned")).fg(theme::TEXT2),
                Line::from(t!("ui.they_still_go_recycle_bin")).fg(theme::TEXT2),
                Line::from(""),
                actions_line(("Y", t!("ui.allow_selecting"), theme::WARN), ("Esc", t!("ui.keep_view_only_recommended"))),
            ],
        };
        self.modal = Modal::Ask(o, lines);
    }

    fn rows_len(&self) -> usize {
        Self::rows(&self.sh.items.lock().unwrap(), self.cat()).len()
    }

    /// Ticks or unticks a row; from the keyboard the cursor then moves on to the next row.
    fn toggle(&mut self, row: usize, advance: bool) {
        let c = self.cat();
        let mut items = self.sh.items.lock().unwrap();
        let rows = Self::rows(&items, c);
        if let Some(&id) = rows.get(row) {
            let it = &mut items[id];
            if it.personal && !self.sh.allow_personal.load(Ordering::Relaxed) {
                drop(items);
                self.modal = Modal::Msg(t!("ui.personal_data_view_only_default").into());
                return;
            }
            if it.action.actionable() {
                it.selected = !it.selected;
            } else {
                drop(items);
                self.modal = Modal::Msg(t!("ui.this_item_view_only_your").into());
                return;
            }
        }
        let n = rows.len();
        drop(items);
        if advance {
            self.state[self.tab].select(Some((row + 1).min(n.saturating_sub(1))));
        }
    }

    fn select_bulk(&mut self, only_old: bool) {
        let c = self.cat();
        if c == Cat::Ram {
            self.modal = Modal::Msg(t!("ui.ram_tab_select_processes_one").into());
            return;
        }
        let mut items = self.sh.items.lock().unwrap();
        for id in Self::rows(&items, c) {
            let it = &mut items[id];
            if !it.action.actionable() || it.caution || it.personal || (c == Cat::Dupes && it.keeper) {
                continue;
            }
            if only_old && age_days(it.newest).map(|d| d < 30).unwrap_or(true) {
                continue;
            }
            if it.action == Action::EmptyBin {
                continue; // emptying the bin is irreversible: tick it by hand
            }
            it.selected = true;
        }
    }

    fn clear_tab(&mut self) {
        let mut items = self.sh.items.lock().unwrap();
        let c = self.cat();
        for it in items.iter_mut().filter(|i| i.cat == c) {
            it.selected = false;
        }
    }

    fn rescan(&mut self) {
        if !self.sh.all_done() || self.disk_walk_running() || self.sh.del_running.load(Ordering::Relaxed) {
            self.modal = Modal::Msg(t!("ui.scanning_wait_scan_finish_before").into());
            return;
        }
        self.sh.items.lock().unwrap().clear();
        for i in 0..NCAT {
            self.sh.files[i].store(0, Ordering::Relaxed);
            self.sh.done[i].store(false, Ordering::Relaxed);
        }
        self.sh.disk_started.store(false, Ordering::Release);
        self.sh.elapsed_ms.store(0, Ordering::Relaxed);
        for s in self.state.iter_mut() {
            s.select(Some(0));
        }
        rebroom_core::scan::start(self.ctx.clone(), self.sh.clone());
    }

    fn confirm(&mut self) {
        if self.sh.del_running.load(Ordering::Relaxed) {
            return;
        }
        let items = self.sh.items.lock().unwrap();
        let sel: Vec<&Item> = items.iter().filter(|i| i.selected && i.status == Status::Pending).collect();
        if sel.is_empty() {
            drop(items);
            self.modal = Modal::Msg(t!("ui.nothing_selected_use_space_tick").into());
            return;
        }
        let sum = |a: Action| -> (usize, u64) {
            let v: Vec<&&Item> = sel.iter().filter(|i| i.action == a).collect();
            (v.len(), v.iter().map(|i| i.bytes).sum())
        };
        let total: u64 = sel.iter().filter(|i| !matches!(i.action, Action::Kill | Action::WslShutdown)).map(|i| i.bytes).sum();
        let mut lines: Vec<Line<'static>> = vec![
            Line::from(vec![tf!("ui.item_count", count = sel.len()).bold(), t!("ui.frees_about").fg(theme::TEXT2), human(total).bold().fg(theme::OK)]),
            Line::from(""),
        ];
        let (n, b) = sum(Action::Delete);
        if n > 0 {
            lines.push(Line::from(tf!("ui.delete_items_can_downloaded_rebuilt", n = n, size = human(b))).fg(theme::TEXT2));
        }
        let (n, b) = sum(Action::Trash);
        if n > 0 {
            lines.push(Line::from(tf!("ui.move_items_recycle_bin_restorable", n = n, size = human(b))).fg(theme::WARN));
        }
        let (n, b) = sum(Action::Kill);
        if n > 0 {
            lines.push(Line::from(tf!("ui.end_processes_ram_unsaved_work", n = n, size = human(b))).fg(theme::DANGER));
        }
        if sum(Action::EmptyBin).0 > 0 {
            lines.push(Line::from(t!("ui.empty_recycle_bin_drive_c")).fg(theme::DANGER));
        }
        if sum(Action::WslShutdown).0 > 0 {
            lines.push(Line::from(t!("ui.shut_down_wsl_stops_every")).fg(theme::DANGER));
        }
        let (nb, bb) = sum(Action::DockerPruneBuild);
        let (ni, bi) = sum(Action::DockerPruneImages);
        let (nc, bc) = sum(Action::DockerPruneContainers);
        if nb + ni + nc > 0 {
            lines.push(Line::from(t!("ui.docker_volumes_not_touched").fg(theme::TEXT2)));
            if nb > 0 { lines.push(Line::from(tf!("ui.build_cache", size = human(bb), action = Action::DockerPruneBuild.label())).fg(theme::TEXT2)); }
            if ni > 0 { lines.push(Line::from(tf!("ui.dangling_images", size = human(bi), action = Action::DockerPruneImages.label())).fg(theme::WARN)); }
            if nc > 0 { lines.push(Line::from(tf!("ui.stopped_containers", size = human(bc), action = Action::DockerPruneContainers.label())).fg(theme::TEXT2)); }
        }
        let (nv, bv) = sum(Action::CompactVhdx);
        if nv > 0 {
            lines.push(Line::from(tf!("ui.compact_vhdx_frees", n = nv, action = Action::CompactVhdx.label(), size = human(bv))).fg(theme::DANGER));
        }
        let (no, bo) = sum(Action::OllamaRm);
        let (nl, bl) = sum(Action::LmStudioRm);
        let (nf, bf) = sum(Action::HfCacheRm);
        if no + nl + nf > 0 {
            lines.push(Line::from(t!("ui.local_ai_models").fg(theme::TEXT2)));
            if no > 0 { lines.push(Line::from(tf!("ui.ollama_items", n = no, size = human(bo))).fg(theme::WARN)); }
            if nl > 0 { lines.push(Line::from(tf!("ui.lm_studio_items", n = nl, size = human(bl))).fg(theme::WARN)); }
            if nf > 0 { lines.push(Line::from(tf!("ui.hf_hub_repos", n = nf, size = human(bf))).fg(theme::TEXT2)); }
        }
        // duplicate groups where every copy is ticked: those will be refused
        let full: Vec<u64> = {
            let mut g: Vec<u64> = sel.iter().filter(|i| i.cat == Cat::Dupes).map(|i| i.group).collect();
            g.sort();
            g.dedup();
            g.into_iter().filter(|gid| items.iter().filter(|o| o.cat == Cat::Dupes && o.group == *gid).all(|o| o.selected)).collect()
        };
        if !full.is_empty() {
            lines.push(Line::from(tf!("ui.duplicate_groups_have_every_copy", groups = format!("{:?}", full))).fg(theme::WARN));
        }
        let caution = sel.iter().filter(|i| i.caution).count();
        if caution > 0 {
            lines.push(Line::from(tf!("ui.items_belong_installed_tools_those", n = caution)).fg(theme::TOOL));
        }
        let docs = self.ctx.home.join("Documents");
        let in_docs = sel.iter().filter(|i| i.paths.iter().any(|p| p.starts_with(&docs))).count();
        if in_docs > 0 {
            lines.push(Line::from(tf!("ui.items_documents_their_ssd_copies", n = in_docs)).fg(theme::WARN));
        }
        lines.push(Line::from(""));
        if self.sh.drop_logins.load(Ordering::Relaxed) {
            lines.push(Line::from(vec![t!("ui.logins_not_kept_you_may").fg(theme::DANGER), t!("ui.l_keep").fg(theme::MUTED)]));
        } else {
            lines.push(Line::from(vec![t!("ui.keeping_logins_sessions_passwords_browsing").fg(theme::OK), t!("ui.l_change").fg(theme::MUTED)]));
        }
        lines.push(Line::from(t!("ui.every_folder_checked_again_right")).fg(theme::OK));
        lines.push(Line::from(""));
        lines.push(actions_line(("Y", t!("ui.clean_now"), theme::OK), ("Esc", t!("ui.cancel"))));
        let ids = sel.iter().map(|i| i.id).collect();
        drop(items);
        self.modal = Modal::Confirm(ids, lines);
    }

    fn apply_results(&mut self) -> Vec<Line<'static>> {
        let res = self.sh.del_results.lock().unwrap().clone();
        let mut items = self.sh.items.lock().unwrap();
        let (mut disk, mut ram, mut fails, mut res_trash) = (0u64, 0u64, Vec::new(), 0usize);
        for (id, st) in res {
            let it = &mut items[id];
            match &st {
                Status::Done(b) => {
                    res_trash += (it.action == Action::Trash) as usize;
                    let is_ram = matches!(it.action, Action::Kill | Action::WslShutdown);
                    if is_ram { ram += b } else { disk += *b }
                }
                Status::Failed(e) => fails.push(format!("{} — {}", it.title, e)),
                Status::Pending => {}
            }
            it.status = st;
            it.selected = false;
        }
        let mut lines = vec![Line::from(vec![t!("ui.freed").fg(theme::OK), human(disk).bold().fg(theme::OK), t!("ui.disk_space").fg(theme::OK)])];
        let kept = self.sh.kept_logins.load(Ordering::Relaxed);
        if kept > 0 {
            lines.push(Line::from(tf!("ui.kept_login_session_history_entries", kept = kept)).fg(theme::OK));
        }
        if ram > 0 {
            lines.push(Line::from(tf!("ui.freed_about_ram", size = human(ram))).fg(theme::OK));
        }
        let trashed = res_trash;
        if trashed > 0 {
            lines.push(Line::from(tf!("ui.undo_hint", n = trashed)).fg(theme::TEXT2));
        }
        if !fails.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(tf!("ui.items_could_not_done_their", count = fails.len())).fg(theme::WARN));
            for f in fails.iter().take(6) {
                lines.push(Line::from(format!("   {f}")).fg(theme::TEXT2));
            }
        }
        let part = self.sh.del_kept.lock().unwrap().clone();
        if !part.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(tf!("ui.items_done_in_part", count = part.len())).fg(theme::WARN));
            for (id, why) in part.iter().take(4) {
                lines.push(Line::from(format!("   {}", items[*id].title)).fg(theme::TEXT2));
                lines.push(Line::from(format!("     {why}")).fg(theme::MUTED));
            }
        }
        lines.push(Line::from(""));
        lines.push(Line::from(tf!("ui.log_path", path = fsx::log_path(&self.ctx.logdir).display())).fg(theme::MUTED));
        lines.push(Line::from(t!("ui.press_any_key_continue")).fg(theme::MUTED));
        lines
    }

    // ------------------------------------------------------------ drawing
    //
    // Layout (wide):                              Layout (narrow, < 100 cols):
    //   header: name ............ disk  RAM         header
    //   ╭ sidebar ╮ ╭ list of the category ╮        ╭ ‹ 1/6 category › ╮
    //   │ 1 ...   │ │ hint                 │        │ list             │
    //   │ total   │ │ rows                 │        │ ─ detail         │
    //   ╰─────────╯ │ ─ detail of the row  │        ╰──────────────────╯
    //               ╰──────────────────────╯        status · selection
    //   status (safe defaults) ...... selection      key hints
    //   key hints

    fn draw(&mut self, f: &mut Frame) {
        let spin = SPIN[(self.t0.elapsed().as_millis() / 100) as usize % SPIN.len()];
        let items = self.sh.items.lock().unwrap().clone();
        let [head, _, body, status, keys] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(8), Constraint::Length(1), Constraint::Length(1)]).areas(f.area());

        self.draw_header(f, head);
        self.side = Rect::default();
        if body.width >= 100 {
            let [side, _, main] = Layout::horizontal([Constraint::Length(32), Constraint::Length(1), Constraint::Fill(1)]).areas(body);
            self.draw_sidebar(f, side, &items, spin);
            self.draw_list(f, main, &items, false);
        } else {
            self.draw_list(f, body, &items, true);
        }
        self.draw_status(f, status, &items);
        f.render_widget(hints(&[("space", t!("ui.select")), ("a", t!("ui.select_all")), ("d", t!("ui.clean")), ("←→", t!("ui.category")), ("?", t!("ui.help")), ("q", t!("ui.quit"))]), keys);

        match &self.modal {
            Modal::None => {}
            Modal::Help => popup(f, t!("ui.help_2"), help_lines(), 84),
            Modal::Msg(m) => popup(f, t!("ui.note"), vec![Line::from(m.clone()), Line::from(""), Line::from(t!("ui.press_any_key")).fg(theme::MUTED)], 64),
            Modal::Confirm(_, lines) => popup(f, t!("ui.confirm_cleanup"), lines.clone(), 84),
            Modal::Ask(_, lines) => popup(f, t!("ui.change_safe_default"), lines.clone(), 84),
            Modal::Result(lines) => popup(f, t!("ui.done"), lines.clone(), 84),
            Modal::Running => {
                let (d, t) = (self.sh.del_done.load(Ordering::Relaxed), self.sh.del_total.load(Ordering::Relaxed).max(1));
                let area = center(f.area(), 72, 7);
                f.render_widget(Clear, area);
                let block = panel(t!("ui.cleaning"), true);
                let inner = block.inner(area);
                f.render_widget(block, area);
                let [g, _, l] = Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Length(1)]).areas(inner);
                f.render_widget(
                    Gauge::default().gauge_style(Style::new().fg(theme::ACCENT).bg(theme::SEL_BG)).ratio(d as f64 / t as f64).label(format!("{d}/{t}")),
                    g,
                );
                f.render_widget(Line::from(format!("{spin} {}", self.sh.del_current.lock().unwrap())).fg(theme::TEXT2), l);
            }
        }
    }

    fn draw_header(&self, f: &mut Frame, area: Rect) {
        let [left, right] = Layout::horizontal([Constraint::Length(12), Constraint::Fill(1)]).areas(area);
        f.render_widget(Line::from(vec![" rebroom ".bold().fg(Color::Black).bg(theme::ACCENT)]), left);
        let meter = |label: &str, free: u64, total: u64, disk: bool, cells: usize| -> Vec<Span<'static>> {
            let used = total.saturating_sub(free) as f64 / total.max(1) as f64;
            let n = ((used * cells as f64).round() as usize).min(cells);
            let lvl = level(free, total, disk);
            let color = match lvl {
                Level::Ok => theme::OK,
                Level::Warn => theme::WARN,
                Level::Low => theme::DANGER,
            };
            let mut v = vec![
                format!("{label}  ").fg(theme::TEXT2),
                "▰".repeat(n).fg(color),
                "▱".repeat(cells - n).fg(theme::MUTED),
                tf!("ui.meter_free", size = human(free)).bold().fg(color),
            ];
            // color is never the only signal
            if lvl == Level::Low {
                v.push(format!(" · {}", t!("ui.meter_low")).bold().fg(theme::DANGER));
            }
            v
        };
        let disk_label = if cfg!(windows) { t!("ui.disk_c") } else { t!("ui.disk") };
        let both = |cells: usize| {
            let mut spans = meter(disk_label, self.disk.0, self.disk.1, true, cells);
            spans.push("    ".into());
            spans.extend(meter("RAM", self.ram.0, self.ram.1, false, cells));
            spans.push(" ".into());
            spans
        };
        // on a narrow terminal the bars go first: labels, numbers and warnings must stay readable
        let mut spans = both(10);
        if Line::from(spans.clone()).width() > right.width as usize {
            spans = both(0);
        }
        f.render_widget(Line::from(spans).right_aligned(), right);
    }

    fn draw_sidebar(&mut self, f: &mut Frame, area: Rect, items: &[Item], spin: &str) {
        // the hint says how to move between categories (the list keeps ↑↓, so focus never moves)
        let block = panel(t!("ui.categories"), false).title(Line::from(" ← → ").right_aligned().fg(theme::MUTED));
        let inner = block.inner(area);
        f.render_widget(block, area);
        // categories, up to four total lines and the scan state after a blank line
        self.side_step = if inner.height >= NCAT as u16 * 2 + 6 { 2 } else { 1 };
        self.side = Rect { height: (NCAT as u16 * self.side_step).min(inner.height), ..inner };
        let home = self.ctx.home.clone();
        let w = inner.width as usize;
        let mut lines = Vec::new();
        for (i, c) in Cat::ALL.iter().enumerate() {
            let busy = !self.sh.done[*c as usize].load(Ordering::Relaxed);
            let size = if *c == Cat::Disk {
                // known without the walk: used space
                if self.disk_walk_running() { spin.to_string() } else { human(self.disk.1.saturating_sub(self.disk.0)) }
            } else if busy {
                spin.to_string()
            } else if *c == Cat::Ram {
                String::new()
            } else {
                let b = reclaimable(items, *c, &home);
                if b > 0 { human(b) } else { "—".into() }
            };
            let name = format!("{}  {}", i + 1, c.name());
            let pad = w.saturating_sub(2 + name.chars().count() + size.chars().count());
            let active = i == self.tab;
            let style = if active { Style::new().bold().fg(Color::White).bg(theme::SEL_BG) } else { Style::new().fg(theme::TEXT2) };
            lines.push(Line::from(vec![
                Span::styled(if active { "▌ " } else { "  " }, Style::new().fg(theme::ACCENT).bg(if active { theme::SEL_BG } else { Color::Reset })),
                Span::styled(format!("{name}{}{size}", " ".repeat(pad)), style),
            ]));
            if self.side_step == 2 {
                lines.push(Line::from(""));
            }
        }
        if self.side_step == 1 {
            lines.push(Line::from(""));
        }
        // only what is on the disk of the meter above; other drives get their own line
        let total: u64 = Cat::FREES_DISK.iter().map(|c| reclaimable(items, *c, &home)).sum();
        let view: u64 = items.iter().filter(|i| i.view_only_disk() && i.other_drive(&home).is_none()).map(|i| i.bytes).sum();
        let elsewhere: u64 = items.iter().filter(|i| pending(i) && i.other_drive(&home).is_some()).map(|i| i.bytes).sum();
        lines.push(Line::from(t!("ui.can_freed")).fg(theme::TEXT2));
        lines.push(Line::from(format!("  {}", human(total))).bold().fg(theme::OK));
        if view > 0 {
            lines.push(Line::from(tf!("ui.view_only_total", size = human(view))).fg(theme::MUTED));
        }
        if elsewhere > 0 {
            lines.push(Line::from(tf!("ui.other_drives_total", size = human(elsewhere))).fg(theme::MUTED));
        }
        lines.push(Line::from(""));
        let el = self.sh.elapsed_ms.load(Ordering::Relaxed);
        lines.push(if self.sh.all_done() {
            Line::from(tf!("ui.scan_done_s", secs = format!("{:.1}", el as f64 / 1000.0))).fg(theme::MUTED)
        } else {
            Line::from(tf!("ui.scanning", spin = spin)).fg(theme::ACCENT)
        });
        f.render_widget(Paragraph::new(lines), inner);
    }

    fn draw_list(&mut self, f: &mut Frame, area: Rect, items: &[Item], narrow: bool) {
        let c = self.cat();
        let rows_ids = Self::rows(items, c);
        let busy = !self.sh.done[c as usize].load(Ordering::Relaxed);
        let title = if narrow { format!("‹ {}/{} {} ›", self.tab + 1, NCAT, c.name()) } else { c.name().to_string() };
        let count = if c == Cat::Disk && busy {
            tf!("ui.files_read", n = self.sh.files[c as usize].load(Ordering::Relaxed))
        } else if busy { t!("ui.scanning_2").to_string() } else { tf!("ui.item_count", count = rows_ids.len()) };
        let block = panel(&title, true).title(Line::from(format!(" {count} ")).right_aligned().fg(theme::MUTED));
        let inner = block.inner(area);
        f.render_widget(block, area);
        let [hint, _, table, rule, detail] =
            Layout::vertical([Constraint::Length(1), Constraint::Length(1), Constraint::Min(3), Constraint::Length(1), Constraint::Length(3)]).areas(inner);
        f.render_widget(Line::from(c.hint()).fg(theme::TEXT2), hint);

        self.table = table;
        let wide = table.width >= 70;
        // width the location column will get (Fill 4 : 5 of what is left), to trim paths from the left
        // duplicates: the file name matters more than the folder
        let (name_fill, loc_fill) = if c == Cat::Dupes { (5u16, 4u16) } else { (4, 5) };
        let free = table.width.saturating_sub(1 + 9 + 6 + 2 * 4 + 2) as usize;
        // round the name column down: the layout gives the leftover cell to the location column,
        // and a name budget one cell too wide would cut off the tag at the end of the name
        let name_share = free * name_fill as usize / (name_fill + loc_fill) as usize;
        let loc_w = free - name_share;
        let name_w = if wide { name_share } else { table.width.saturating_sub(1 + 9 + 2 * 2 + 2) as usize };
        let max = rows_ids.iter().map(|&i| items[i].bytes).max().unwrap_or(1).max(1);
        let allow_personal = self.sh.allow_personal.load(Ordering::Relaxed);
        let st = &mut self.state[self.tab];
        if st.selected().map(|s| s >= rows_ids.len()).unwrap_or(true) {
            st.select(Some(rows_ids.len().saturating_sub(1).min(st.selected().unwrap_or(0))));
        }
        let rows: Vec<Row> = rows_ids
            .iter()
            .map(|&i| {
                let it = &items[i];
                let locked = !it.action.actionable() || (it.personal && !allow_personal);
                let (mark, mark_style) = if locked {
                    ("·", Style::new().fg(theme::MUTED))
                } else if it.selected {
                    ("●", Style::new().fg(theme::OK).bold())
                } else {
                    ("○", Style::new().fg(theme::TEXT2))
                };
                let name_color = if c == Cat::Disk {
                    Color::White // every row is view only here: gray would say nothing
                } else if locked {
                    theme::MUTED
                } else {
                    match it.action {
                        Action::Trash => theme::WARN,
                        Action::Kill | Action::WslShutdown | Action::EmptyBin => theme::DANGER,
                        Action::DockerPruneBuild | Action::DockerPruneContainers => theme::TEXT2,
                        Action::DockerPruneImages | Action::CompactVhdx => theme::DANGER,
                        Action::OllamaRm | Action::LmStudioRm => theme::WARN,
                        Action::HfCacheRm => theme::TEXT2,
                        Action::Delete if it.caution => theme::TOOL,
                        _ => Color::White,
                    }
                };
                let other = it.other_drive(&self.ctx.home).map(|d| tf!("ui.on_drive", drive = d));
                let tag: Option<(&str, Color)> = if c == Cat::Disk {
                    None
                } else if let Some(o) = &other {
                    Some((o, theme::WARN)) // cleaning it does not help the disk of the meter
                } else if c == Cat::Dupes && it.keeper {
                    Some((t!("ui.keep"), theme::OK))
                } else if it.personal {
                    Some((t!("ui.personal"), theme::MUTED))
                } else if it.caution {
                    Some((t!("ui.tool"), theme::TOOL))
                } else if it.action == Action::Review {
                    Some((t!("model.view_only"), theme::MUTED))
                } else {
                    None
                };
                // the tag always stays visible: the name is shortened with "…" instead
                let tag_w = tag.map(|(t, _)| t.chars().count() + 2).unwrap_or(0);
                let mut name = vec![Span::styled(head(&it.title, name_w.saturating_sub(tag_w)), Style::new().fg(name_color))];
                if let Some((t, col)) = tag {
                    name.push(Span::styled(format!("  {t}"), Style::new().fg(col).italic()));
                }
                let mut cells = vec![Cell::from(mark).style(mark_style), Cell::from(Line::from(name))];
                if wide {
                    cells.push(Cell::from(tail(&it.detail, loc_w)).fg(theme::MUTED));
                }
                cells.push(Cell::from(Line::from(human(it.bytes)).right_aligned()).style(Style::new().bold().fg(if locked && c != Cat::Disk { theme::MUTED } else { Color::White })));
                if wide {
                    cells.push(Cell::from(bar(it.bytes, max, 6)).fg(if locked && c != Cat::Disk { theme::MUTED } else { theme::ACCENT }));
                }
                let mut r = Row::new(cells);
                if c == Cat::Dupes && it.group % 2 == 1 {
                    r = r.style(Style::new().bg(theme::BAND_BG)); // copies of one file share a shade
                }
                if matches!(it.status, Status::Failed(_)) {
                    r = r.style(Style::new().add_modifier(Modifier::CROSSED_OUT));
                }
                r
            })
            .collect();
        let widths: Vec<Constraint> = if wide {
            vec![Constraint::Length(1), Constraint::Fill(name_fill), Constraint::Fill(loc_fill), Constraint::Length(9), Constraint::Length(6)]
        } else {
            vec![Constraint::Length(1), Constraint::Fill(1), Constraint::Length(9)]
        };
        let empty = rows.is_empty();
        let t = Table::new(rows, widths).column_spacing(2).row_highlight_style(Style::new().bg(theme::SEL_BG)).highlight_symbol("▌ ");
        f.render_stateful_widget(t, table, st);
        if empty {
            let msg = if busy { t!("ui.scanning_3") } else { t!("ui.nothing_left_clean_here") };
            f.render_widget(Line::from(msg).centered().fg(theme::TEXT2), center(table, table.width, 1));
        }

        // detail of the highlighted row, under a thin rule
        f.render_widget(Line::from("─".repeat(rule.width as usize)).fg(theme::MUTED), rule);
        let lines = match st.selected().and_then(|s| rows_ids.get(s)) {
            Some(&i) => {
                let it = &items[i];
                let unit = if it.cat == Cat::Ram { t!("ui.processes") } else { t!("ui.files") };
                let mut head = vec![it.title.clone().bold(), "   ".into(), it.action.label().fg(theme::ACCENT), format!("   {} {unit}", it.files).fg(theme::TEXT2)];
                if let Some(d) = age_days(it.newest) {
                    head.push(tf!("ui.last_changed_days_ago", d = d).fg(theme::TEXT2));
                }
                let mut l = vec![Line::from(head), Line::from(it.note.clone()).fg(theme::TEXT2)];
                if let Status::Failed(e) = &it.status {
                    l.push(Line::from(tf!("ui.last_attempt_failed", e = e)).fg(theme::WARN));
                } else {
                    let paths: Vec<String> = it.paths.iter().take(2).map(|p| rebroom_core::scan::rel(&self.ctx, p)).collect();
                    let more = if it.paths.len() > 2 { tf!("ui.more_places", more = it.paths.len() - 2) } else { String::new() };
                    l.push(Line::from(format!("{}{more}", if paths.is_empty() { it.detail.clone() } else { paths.join("   ") })).fg(theme::MUTED));
                }
                l
            }
            None => vec![],
        };
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), detail);
    }

    fn draw_status(&self, f: &mut Frame, area: Rect, items: &[Item]) {
        let [left, right] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(34)]).areas(area);
        let logins = if self.sh.drop_logins.load(Ordering::Relaxed) {
            t!("ui.logins_not_kept").fg(theme::DANGER)
        } else {
            t!("ui.logins_kept").fg(theme::OK)
        };
        let personal = if self.sh.allow_personal.load(Ordering::Relaxed) {
            t!("ui.personal_data_selectable").fg(theme::WARN)
        } else {
            t!("ui.personal_data_view_only").fg(theme::TEXT2)
        };
        f.render_widget(Line::from(vec![" ".into(), logins, "  ·  ".fg(theme::MUTED), personal]), left);
        let sel: Vec<&Item> = items.iter().filter(|i| i.selected && i.status == Status::Pending).collect();
        let line = if sel.is_empty() {
            Line::from(t!("ui.nothing_selected")).fg(theme::MUTED)
        } else {
            let disk: u64 = sel.iter().filter(|i| !matches!(i.action, Action::Kill | Action::WslShutdown)).map(|i| i.bytes).sum();
            Line::from(vec![tf!("ui.selected_items", count = sel.len(), size = human(disk)).bold().fg(Color::Black).bg(theme::OK), " ".into()])
        };
        f.render_widget(line.right_aligned(), right);
    }
}

/// One place for every color: hierarchy comes from layout and weight, color only reinforces it.
mod theme {
    use ratatui::style::Color;
    pub const ACCENT: Color = Color::Cyan;
    pub const OK: Color = Color::Green;
    pub const WARN: Color = Color::Yellow;
    pub const DANGER: Color = Color::LightRed;
    pub const TOOL: Color = Color::Magenta;
    /// secondary text that must stay readable
    pub const TEXT2: Color = Color::Gray;
    /// borders, optional hints, view-only rows
    pub const MUTED: Color = Color::DarkGray;
    pub const SEL_BG: Color = Color::Indexed(237);
    /// faint band that groups the copies of one duplicate
    pub const BAND_BG: Color = Color::Indexed(235);
}

/// Rounded panel with inner padding; the focused one gets the accent border.
fn panel(title: &str, focused: bool) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(if focused { theme::ACCENT } else { theme::MUTED }))
        .title(Line::from(format!(" {title} ")).bold().fg(if focused { Color::White } else { theme::TEXT2 }))
        .padding(Padding::new(2, 2, 1, 0))
}

/// Key hints: key in accent, label in gray, generous spacing.
fn hints(keys: &[(&str, &str)]) -> Line<'static> {
    let mut spans = vec![Span::raw(" ")];
    for (k, label) in keys {
        spans.push(Span::styled(k.to_string(), Style::new().fg(theme::ACCENT).bold()));
        spans.push(Span::styled(format!(" {label}    "), Style::new().fg(theme::TEXT2)));
    }
    Line::from(spans)
}

/// Action row for dialogs, e.g. [Y] Clean now   [Esc] Cancel
pub(crate) fn actions_line(primary: (&str, &str, Color), secondary: (&str, &str)) -> Line<'static> {
    Line::from(vec![
        format!(" {} ", primary.0).bold().fg(Color::Black).bg(primary.2),
        format!(" {}", primary.1).bold().fg(primary.2),
        "      ".into(),
        format!(" {} ", secondary.0).fg(Color::Black).bg(theme::TEXT2),
        format!(" {}", secondary.1).fg(theme::TEXT2),
    ])
}

/// Still to be cleaned, and allowed by the safe defaults.
fn pending(i: &Item) -> bool {
    i.frees_disk() && !i.personal && !matches!(i.status, Status::Done(_))
}

fn reclaimable(items: &[Item], c: Cat, home: &std::path::Path) -> u64 {
    items.iter().filter(|i| i.cat == c && pending(i) && i.other_drive(home).is_none()).map(|i| i.bytes).sum()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Level {
    Ok,
    Warn,
    Low,
}

/// Disk: warning under 20% or 20 GB free, low under 10% or 10 GB (Explorer turns its bar red at
/// about 90% used; the GB floor catches big disks). RAM swings, so only the share counts: warning
/// under 25% available, low under 10%. An unknown total counts as fine.
pub(crate) fn level(free: u64, total: u64, disk: bool) -> Level {
    const GB: u64 = 1 << 30;
    if total == 0 {
        return Level::Ok;
    }
    let share = free as f64 / total as f64;
    let (low, warn) = if disk { (share < 0.10 || free < 10 * GB, share < 0.20 || free < 20 * GB) } else { (share < 0.10, share < 0.25) };
    if low {
        Level::Low
    } else if warn {
        Level::Warn
    } else {
        Level::Ok
    }
}

fn bar(v: u64, max: u64, w: usize) -> String {
    let n = ((v as f64 / max as f64) * w as f64).round() as usize;
    let n = if v > 0 { n.max(1) } else { 0 }.min(w);
    format!("{}{}", "▰".repeat(n), "▱".repeat(w - n))
}

/// Where the logs are, as the user would type it.
const LOG_DIR_HINT: &str = if cfg!(windows) {
    "%LOCALAPPDATA%\\rebroom\\"
} else if cfg!(target_os = "macos") {
    "~/Library/Application Support/rebroom/"
} else {
    "~/.local/share/rebroom/"
};

/// Shorten text at the end with "…".
fn head(s: &str, w: usize) -> String {
    if s.chars().count() <= w || w < 2 {
        return s.to_string();
    }
    format!("{}…", s.chars().take(w - 1).collect::<String>())
}

/// Keep the end of a path (the project/file name is the useful part): "…\\Projects\\webapp".
fn tail(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n <= w || w < 2 {
        return s.to_string();
    }
    format!("…{}", s.chars().skip(n - (w - 1)).collect::<String>())
}

fn center(area: Rect, w: u16, h: u16) -> Rect {
    let [r] = Layout::horizontal([Constraint::Length(w.min(area.width))]).flex(Flex::Center).areas(area);
    let [r] = Layout::vertical([Constraint::Length(h.min(area.height))]).flex(Flex::Center).areas(r);
    r
}

/// Centered dialog sized to its wrapped content, so the action row is never cut off.
/// On a short terminal the blank spacer lines and the vertical padding are dropped first.
fn popup(f: &mut Frame, title: &str, mut lines: Vec<Line<'static>>, w: u16) {
    let w = w.min(f.area().width);
    let inner = w.saturating_sub(6).max(1) as usize; // border 2 + padding 4
    let height = |ls: &[Line]| ls.iter().map(|l| l.width().max(1).div_ceil(inner)).sum::<usize>() as u16;
    let mut pad = 1;
    if height(&lines) + 4 > f.area().height {
        lines.retain(|l| l.width() > 0);
        pad = 0;
    }
    let h = height(&lines) + 2 + 2 * pad; // border 2 + padding
    let area = center(f.area(), w, h);
    f.render_widget(Clear, area);
    let block = panel(title, true).padding(Padding::new(2, 2, pad, pad));
    f.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: false }), area);
}

fn help_lines() -> Vec<Line<'static>> {
    let section = |t: &str| Line::from(t.to_string()).bold().fg(Color::White);
    let row = |k: &str, d: &str| Line::from(vec![format!("  {k:<15}").fg(theme::ACCENT).bold(), d.to_string().fg(theme::TEXT2)]);
    let legend = |sym: &str, col: Color, d: &str| Line::from(vec![format!("  {sym:<15}").fg(col), d.to_string().fg(theme::TEXT2)]);
    vec![
        section(t!("ui.move")),
        row("← →  1-7", t!("ui.switch_category")),
        row("↑ ↓  PgUp PgDn", t!("ui.move_between_rows")),
        row(t!("ui.mouse"), t!("ui.mouse_help")),
        Line::from(""),
        section(t!("ui.select_clean")),
        row("space", t!("ui.select_unselect_current_row")),
        row("a", t!("ui.select_all_here_not_kept")),
        row("o", t!("ui.select_only_items_unchanged_30")),
        row("n", t!("ui.unselect_all_category")),
        row("d", t!("ui.clean_selected_items_always_asks")),
        row("r", t!("ui.scan_again")),
        Line::from(""),
        section(t!("ui.safe_defaults_asks_before_changing")),
        row("L", t!("ui.keep_logins_passwords_history_kept")),
        row("P", t!("ui.allow_old_claude_chats_view")),
        Line::from(""),
        section(t!("ui.colors")),
        legend(t!("ui.white"), Color::White, t!("ui.deleted_can_downloaded_rebuilt_again")),
        legend(t!("ui.yellow"), theme::WARN, t!("ui.moved_recycle_bin_restorable")),
        legend(t!("ui.purple"), theme::TOOL, t!("ui.belongs_installed_tool_reinstall_after")),
        legend(t!("ui.red"), theme::DANGER, t!("ui.ends_processes_can_not_restored")),
        legend(t!("ui.gray"), theme::MUTED, t!("ui.view_only_2")),
        Line::from(""),
        Line::from(tf!("ui.log_dir_press_any", path = LOG_DIR_HINT)).fg(theme::MUTED),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    const GB: u64 = 1 << 30;

    #[test]
    fn meter_levels() {
        assert_eq!(level(13 * GB, 237 * GB, true), Level::Low); // 94% used: over 10 GB but under 10% free
        assert_eq!(level(15 * GB, 500 * GB, true), Level::Low); // 3% free
        assert_eq!(level(9 * GB, 2000 * GB, true), Level::Low); // big disk, few GB left
        assert_eq!(level(150 * GB, 1000 * GB, true), Level::Warn); // 15% free
        assert_eq!(level(300 * GB, 1000 * GB, true), Level::Ok);
        assert_eq!(level(2 * GB, 16 * GB, false), Level::Warn); // RAM by share only
        assert_eq!(level(GB, 16 * GB, false), Level::Low);
        assert_eq!(level(8 * GB, 16 * GB, false), Level::Ok);
        assert_eq!(level(0, 0, true), Level::Ok);
    }
}

/// Renders every tab and dialog into an in-memory terminal and prints it (no console needed).
pub fn render_selftest(ctx: Arc<Ctx>, sh: Arc<Shared>, w: u16, h: u16) -> std::io::Result<()> {
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;
    let mut term = Terminal::new(TestBackend::new(w, h))?;
    rebroom_core::disk_map::start(ctx.clone(), sh.clone());
    while !sh.done[Cat::Disk as usize].load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut app = App::new(ctx, sh);
    let dump = |term: &Terminal<TestBackend>, label: &str| {
        let buf = term.backend().buffer();
        println!("----- {label} ({w}x{h})");
        for y in 0..buf.area.height {
            let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            println!("{}", line.trim_end());
        }
    };
    for t in 0..NCAT {
        app.tab = t;
        term.draw(|f| app.draw(f))?;
        dump(&term, &format!("tab {t}"));
    }
    // every row of every tab can be highlighted; the detail of each %TEMP% row is shown
    for t in 0..NCAT {
        app.tab = t;
        let ids = App::rows(&app.sh.items.lock().unwrap(), app.cat());
        for (r, id) in ids.iter().enumerate() {
            app.state[t].select(Some(r));
            term.draw(|f| app.draw(f))?;
            let it = app.sh.items.lock().unwrap()[*id].clone();
            if it.cat == Cat::Temp && it.paths.first().map(|p| p.starts_with(&app.ctx.temp)).unwrap_or(false) {
                dump(&term, &format!("temp row: {}", it.title));
            }
        }
        app.state[t].select(if ids.is_empty() { None } else { Some(0) });
    }
    app.tab = 0;
    // meters at their warning and low levels
    app.disk = (15 << 30, 500 << 30);
    app.ram = (1 << 30, 16 << 30);
    app.last_refresh = Instant::now() + Duration::from_secs(3600);
    term.draw(|f| app.draw(f))?;
    dump(&term, "low meters");
    // mouse: a click on a category switches to it, a click in the confirm dialog does nothing
    let click = |x: u16, y: u16| MouseEvent { kind: MouseEventKind::Down(MouseButton::Left), column: x, row: y, modifiers: ratatui::crossterm::event::KeyModifiers::NONE };
    if app.side.height > 0 {
        app.on_mouse(click(app.side.x + 2, app.side.y + app.side_step));
        assert_eq!(app.tab, 1, "click on the second category");
    }
    app.tab = 0;
    term.draw(|f| app.draw(f))?;
    // a click on the mark ticks the row (and leaves the cursor there); a second click unticks it
    if app.rows_len() > 0 {
        let ticked = |app: &App| app.sh.items.lock().unwrap().iter().filter(|i| i.selected).count();
        app.on_mouse(click(app.table.x + 2, app.table.y));
        let after_first = ticked(&app);
        assert!(after_first == 1 || matches!(app.modal, Modal::Msg(_)), "click on the mark ticks the row");
        assert_eq!(app.state[0].selected(), Some(0), "a click does not move the cursor on");
        app.modal = Modal::None;
        app.on_mouse(click(app.table.x + 2, app.table.y));
        assert_eq!(ticked(&app), 0, "a second click unticks it");
        app.modal = Modal::None;
    }
    app.on_key(KeyCode::Char('a'));
    app.on_key(KeyCode::Char('d'));
    term.draw(|f| app.draw(f))?;
    dump(&term, "confirm");
    let area = term.backend().buffer().area;
    for y in 0..area.height {
        app.on_mouse(click(area.width / 2, y));
    }
    assert!(matches!(app.modal, Modal::Confirm(..)), "a click never answers the confirm dialog");
    app.modal = Modal::Help;
    term.draw(|f| app.draw(f))?;
    dump(&term, "help");
    app.on_key(KeyCode::Esc);
    app.on_key(KeyCode::Char('n'));
    for (k, label) in [('l', "ask logins"), ('p', "ask personal")] {
        app.on_key(KeyCode::Char(k));
        term.draw(|f| app.draw(f))?;
        dump(&term, label);
        app.on_key(KeyCode::Esc); // any key other than Y keeps the safe default
    }
    assert!(!app.sh.drop_logins.load(Ordering::Relaxed) && !app.sh.allow_personal.load(Ordering::Relaxed));
    // the result dialog after a cleanup with items in the bin points at `rebroom undo`, uncut
    let (trash, other): (Vec<Item>, Vec<Item>) = app.sh.items.lock().unwrap().iter().cloned().partition(|i| i.action == Action::Trash);
    if let Some(t) = trash.first() {
        let mut res = vec![(t.id, Status::Done(t.bytes))];
        res.extend(other.iter().take(2).map(|o| (o.id, Status::Failed("in use".into()))));
        // and an item done in part says what was left and who holds it
        if let Some(o) = other.get(2) {
            res.push((o.id, Status::Done(o.bytes / 2)));
            let why = tf!("lockers.files_open_in", n = 1, who = "Google Chrome (PID 884)");
            *app.sh.del_kept.lock().unwrap() = vec![(o.id, why)];
        }
        *app.sh.del_results.lock().unwrap() = res;
        app.modal = Modal::Result(app.apply_results());
        term.draw(|f| app.draw(f))?;
        dump(&term, "result");
        let buf = term.backend().buffer();
        let screen: Vec<String> = (0..buf.area.height).map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()).collect();
        let hint = tf!("ui.undo_hint", n = 1);
        assert!(screen.iter().any(|l| l.contains(&hint)), "the undo hint is shown whole");
        if other.len() > 2 {
            assert!(screen.iter().any(|l| l.contains("Google Chrome (PID 884)")), "the part left and its holder are shown");
        }
    }
    Ok(())
}
