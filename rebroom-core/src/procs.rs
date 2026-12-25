// SPDX-License-Identifier: GPL-3.0-or-later
//! RAM: memory-hungry apps grouped by name, forgotten/duplicate dev servers, WSL.
//! Only lists; killing happens in actions.rs after explicit confirmation.

use crate::model::{Action, Cat, Ctx, Item, Shared};
use crate::{t, tf};
use std::collections::{HashMap, HashSet};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const DEV_RUNTIMES: &[&str] = &["node", "bun", "deno", "python", "pythonw", "esbuild", "workerd", "java", "dotnet", "php", "ruby", "uvicorn"];
const DEV_HINTS: &[&str] = &[
    "vite", "wrangler", "next dev", "next-server", "nuxt", "webpack", "astro", "remix", "nodemon", "ts-node-dev",
    "tsx watch", "uvicorn", "flask", "runserver", "jupyter", "streamlit", "gradio", "serve", " dev", "--watch", "watch ",
    "storybook", "expo start", "react-scripts start", "http.server", "live-server", "json-server",
];
/// Tool processes that look like node/python but belong to editors/agents: never offered.
const NOT_DEV: &[&str] = &[
    "claude", "anthropic", "mcp", "copilot", "language-server", "languageserver", "tsserver", "extensionhost",
    "eslintserver", "typingsinstaller", "pylance", "jedi", "codex", "cursor", "windsurf", "gemini",
];
/// Windows/system processes: shown for information, never killable from here.
const SYSTEM: &[&str] = &[
    "system", "registry", "smss", "csrss", "wininit", "services", "lsass", "winlogon", "svchost", "dwm", "explorer",
    "msmpeng", "memory compression", "fontdrvhost", "searchhost", "startmenuexperiencehost", "shellexperiencehost",
    "runtimebroker", "sihost", "ctfmon", "audiodg", "spoolsv", "nissrv", "securityhealthservice", "taskhostw",
    "textinputhost", "lockapp", "dllhost", "conhost", "wmiprvse", "idle", "secure system", "vmcompute", "vmms",
];

fn base_name(n: &str) -> String {
    n.to_lowercase().trim_end_matches(".exe").to_string()
}

pub fn snapshot() -> System {
    let mut s = System::new();
    s.refresh_memory();
    s.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_memory()
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always)
            .with_exe(UpdateKind::Always),
    );
    s
}

/// This process and its ancestors (terminal, shell, Claude...) are never offered for killing.
pub fn protected_pids(s: &System) -> HashSet<u32> {
    let mut set = HashSet::new();
    let mut cur = Some(Pid::from_u32(std::process::id()));
    while let Some(p) = cur {
        if !set.insert(p.as_u32()) {
            break;
        }
        cur = s.process(p).and_then(|pr| pr.parent());
    }
    set
}

pub fn scan(ctx: &Ctx, sh: &Shared) {
    if ctx.test {
        return;
    }
    let c = Cat::Ram;
    sh.set_phase(c, t!("procs.reading_process_list"));
    let s = snapshot();
    let protect = protected_pids(&s);
    let protect_names: HashSet<String> = protect.iter().filter_map(|p| s.process(Pid::from_u32(*p))).map(|p| base_name(&p.name().to_string_lossy())).collect();
    sh.files[c as usize].store(s.processes().len() as u64, std::sync::atomic::Ordering::Relaxed);

    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, p) in s.processes() {
        if let Some(pp) = p.parent() {
            children.entry(pp.as_u32()).or_default().push(pid.as_u32());
        }
    }
    let ports = crate::platform::ports::listening();
    // every PID in a process tree (a dev server's port is often held by a child)
    let tree_pids = |root: u32| -> Vec<u32> {
        let (mut out, mut stack, mut seen) = (vec![], vec![root], HashSet::new());
        while let Some(x) = stack.pop() {
            if seen.insert(x) {
                out.push(x);
                if let Some(ch) = children.get(&x) {
                    stack.extend(ch);
                }
            }
        }
        out
    };
    let tree_mem = |root: u32| -> (u64, usize) {
        let (mut mem, mut n, mut stack, mut seen) = (0u64, 0usize, vec![root], HashSet::new());
        while let Some(x) = stack.pop() {
            if !seen.insert(x) {
                continue;
            }
            if let Some(p) = s.process(Pid::from_u32(x)) {
                mem += p.memory();
                n += 1;
            }
            if let Some(ch) = children.get(&x) {
                stack.extend(ch);
            }
        }
        (mem, n)
    };

    // --- dev servers (top-level of their own process tree)
    let is_dev = |pid: u32| -> Option<String> {
        let p = s.process(Pid::from_u32(pid))?;
        let name = base_name(&p.name().to_string_lossy());
        if !DEV_RUNTIMES.contains(&name.as_str()) || protect.contains(&pid) {
            return None;
        }
        let cmd = p.cmd().iter().map(|a| a.to_string_lossy()).collect::<Vec<_>>().join(" ").to_lowercase();
        if NOT_DEV.iter().any(|h| cmd.contains(h)) {
            return None;
        }
        DEV_HINTS.iter().any(|h| cmd.contains(h)).then_some(cmd)
    };
    let mut devs: Vec<(u32, String)> = Vec::new();
    for pid in s.processes().keys().map(|p| p.as_u32()) {
        if let Some(cmd) = is_dev(pid) {
            let parent_is_dev = s.process(Pid::from_u32(pid)).and_then(|p| p.parent()).map(|pp| is_dev(pp.as_u32()).is_some()).unwrap_or(false);
            if !parent_is_dev {
                devs.push((pid, cmd));
            }
        }
    }
    let mut dup_count: HashMap<String, usize> = HashMap::new();
    for (pid, cmd) in &devs {
        let cwd = s.process(Pid::from_u32(*pid)).and_then(|p| p.cwd()).map(|c| c.display().to_string()).unwrap_or_default();
        *dup_count.entry(format!("{cmd}|{cwd}")).or_default() += 1;
    }
    for (pid, cmd) in &devs {
        let p = s.process(Pid::from_u32(*pid)).unwrap();
        let cwd = p.cwd().map(|c| c.display().to_string()).unwrap_or_default();
        let (mem, n) = tree_mem(*pid);
        let hours = p.run_time() / 3600;
        let hint = DEV_HINTS.iter().find(|h| cmd.contains(*h)).map(|h| h.trim()).unwrap_or("dev");
        let listen = crate::platform::ports::label(&ports, tree_pids(*pid));
        let mut it = Item::new(Cat::Ram, format!("{} ({}){listen} · PID {}", hint, base_name(&p.name().to_string_lossy()), pid), Action::Kill);
        it.detail = if cwd.is_empty() { cmd.chars().take(120).collect() } else { cwd.clone() };
        let mut notes = vec![tf!("procs.processes_running_h", n = n, hours = hours)];
        if dup_count.get(&format!("{cmd}|{cwd}")).copied().unwrap_or(0) > 1 {
            notes.push(t!("procs.running_twice").into());
        }
        if hours >= 12 {
            notes.push(t!("procs.possibly_forgotten").into());
        }
        it.note = notes.join(" · ");
        it.bytes = mem;
        it.files = n as u64;
        it.pids = vec![*pid];
        it.starts = vec![p.start_time()];
        sh.push(it);
    }

    // --- apps grouped by name
    let mut groups: HashMap<String, (u64, Vec<u32>)> = HashMap::new();
    for (pid, p) in s.processes() {
        let e = groups.entry(base_name(&p.name().to_string_lossy())).or_default();
        e.0 += p.memory();
        e.1.push(pid.as_u32());
    }
    let mut gv: Vec<_> = groups.into_iter().filter(|(_, (m, _))| *m >= 150 * 1024 * 1024).collect();
    gv.sort_by_key(|(_, (m, _))| std::cmp::Reverse(*m));
    for (name, (mem, pids)) in gv.into_iter().take(20) {
        let (action, note) = if name.starts_with("vmmem") {
            (Action::WslShutdown, t!("procs.wsl_memory_linux_docker_shutting").to_string())
        } else if SYSTEM.contains(&name.as_str()) {
            (Action::Review, t!("procs.system_process_not_ended").to_string())
        } else if protect_names.contains(&name) || pids.iter().any(|p| protect.contains(p)) {
            (Action::Review, t!("procs.runs_this_tool_terminal_shell").to_string())
        } else {
            (Action::Kill, tf!("procs.memory_every_process_this_name", count = pids.len()))
        };
        let listen = crate::platform::ports::label(&ports, pids.iter().copied());
        let mut it = Item::new(Cat::Ram, format!("{name} ×{}{listen}", pids.len()), action);
        it.detail = t!("procs.app").into();
        it.note = note;
        it.bytes = mem;
        it.files = pids.len() as u64;
        it.starts = pids.iter().map(|p| s.process(Pid::from_u32(*p)).map(|x| x.start_time()).unwrap_or(0)).collect();
        it.pids = pids;
        it.group = 1; // marks "app group" rows
        sh.push(it);
    }
    sh.set_phase(c, tf!("procs.free_ram", free = crate::fsx::human(s.available_memory()), total = crate::fsx::human(s.total_memory())));
}
