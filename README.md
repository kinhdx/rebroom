# rebroom

Terminal tool (Windows; Linux tested; macOS view only for now) that finds and safely cleans data
you can get back: dependency/build folders of dev projects, package-manager caches, caches of AI
tools and editors, old temp files, duplicate files and forgotten dev processes.

```
 rebroom                                Disk C  ▰▰▰▰▰▰▰▰▰▰  9.9 GB free · low    RAM  ▰▰▰▰▰▰▰▰▰▱  1.4 GB free

╭ Categories ───────────── ← → ╮ ╭ Dev projects ──────────────────────────────────────────── 6 items ╮
│  ▌ 1  Dev projects     1 MB  │ │  Project dependencies and build output — reinstall / rebuild      │
│    2  Tool caches    306 KB  │ │                                                                   │
│    3  AI caches        1 MB  │ │  ▌ ○  Rust target     ~\Documents\Projects\rusty   400 KB  ▰▰▰▰▰▰ │
│    4  Temp & system  761 KB  │ │    ○  node_modules    ~\Documents\Projects\webapp  360 KB  ▰▰▰▰▰▱ │
│    5  Duplicates       4 MB  │ │    ○  Python venv     ~\Documents\Projects\py      251 KB  ▰▰▰▰▱▱ │
│    6  RAM                    │ │  ───────────────────────────────────────────────────────────────  │
│    7  Whole disk   227.2 GB  │ │  Rust target   delete   1 files   last changed 0 days ago         │
│    Can be freed   8 MB       │ │  rebuild: cargo build                                             │
│    + 240 KB view only        │ │                                                                   │
╰──────────────────────────────╯ ╰───────────────────────────────────────────────────────────────────╯
 ✓ Logins kept  ·  Personal data: view only                                          Nothing selected
```

(The screen on the test tree of this repository, shortened.)

![The first five category screens of rebroom, drawn by the program on the test tree of this repository](docs/img/rebroom-demo.gif)

## Why rebroom

- **It knows where a developer's disk goes.** Dependency and build folders, package caches, AI models
  one by one (Hugging Face, Ollama, LM Studio), editor and AI-tool caches, Docker leftovers, and the
  WSL disk file that stays large after you delete things inside it.
- **It says why each item can go and how to get it back** ("rebuild: cargo build", "downloads again"),
  and what cannot be undone.
- **You stay logged in.** Cookies, sessions, saved passwords and CLI tokens are kept by default.
- **Nothing is removed until you tick it and confirm.** Every path is checked again right before removal.
- **One file, no network code, no telemetry.** See [PRIVACY.md](PRIVACY.md).

| | Disk Cleanup / Storage Sense | rebroom |
|---|---|---|
| Windows temp files, Recycle Bin | yes | yes (temp entries older than 7 days) |
| Dependency and build folders of projects | no | yes, recognised by a marker file |
| Package-manager caches | no | yes |
| AI models and AI-tool caches | no | yes, per model |
| Shrinking the WSL disk file | no | yes (asks for administrator rights) |
| Duplicate files | no | yes, to the Recycle Bin |
| Windows Update and system files | yes | view only |

On Linux the caches are looked up in the XDG folders (`~/.cache`, `~/.config`, `~/.local/share`),
duplicates go to the freedesktop Trash (`~/.local/share/Trash`, restorable from a file manager;
files on another volume are refused), and old `/tmp` entries are only shown, never deleted.
WSL, Docker VHDX, the Recycle Bin size and `C:\` system files are Windows-only.

```
rebroom        full-screen UI: category sidebar + one list (←→ category, space tick, d clean, ? help)
rebroom scan   text report, deletes nothing
rebroom disk   what fills the whole disk, largest first (reads every folder, so it takes longer)
rebroom clean "uv cache,npm cache" [--yes]
               clean items whose name contains one of the phrases (without --yes: show the plan only)
               --drop-logins     do not keep logins/sessions (default: keep)
               --allow-personal  allow personal data such as old AI chats (default: view only)
               item names follow the interface language ("Recycle Bin" / "Thùng rác")
rebroom undo [--yes]
               show the last cleanup; with --yes put back what went to the Recycle Bin / Trash
               (deleted caches and other actions cannot be undone, and the list says so)
rebroom schedule on|off|status [--daily] [--min-gb N]
               Windows: a Task Scheduler task runs `rebroom notify` every Monday (or every day)
               at 10:00 and shows a notification when N GB (default 5) can be freed or the disk
               is low (and at least 1 GB can be freed). It only scans and never deletes anything
--card         with scan, or clean --yes: print a small summary card to share (no paths in it)
--no-mouse     full-screen UI without the mouse (the mouse is on by default)
--lang en|vi   interface language; also REBROOM_LANG. Default: the Windows display language
               (LC_ALL / LC_MESSAGES / LANG elsewhere), else English
```

Interface text lives in `rebroom-core/locales/<lang>.toml` (`key = "text"`, `{name}` is filled in
by the program) and is built into the binary. `cargo test` checks that every locale has the same
keys and placeholders and that the code uses exactly the keys in the files.

## Install

Windows, with [Scoop](https://scoop.sh):

```
scoop bucket add rebroom https://github.com/kinhdx/scoop-rebroom
scoop install rebroom
```

Or download the archive for your system from the [Releases page](https://github.com/kinhdx/rebroom/releases), check it against `SHA256SUMS`, unpack it
and put `rebroom` in a folder on your `PATH`. The beta is not code-signed, so Windows SmartScreen shows
a warning: see [known issues](docs/known-issues.md). The scheduled check only exists after you turn it
on with `rebroom schedule on`.

A paid desktop app for Windows is planned; this command-line tool stays free and open source.
[Get notified when the app is ready](https://kinhdx.github.io/rebroom/).

## Safe defaults (asked before changing)

- **L — keep logins (default ON).** When cleaning browser, Electron/AI-tool and temp folders, anything that
  looks like a login, session, cookie, saved password/form, browsing history or CLI token is kept
  (`Cookies`, `Login Data`, `History`, `Local Storage`, `*token*`, `*session*`, `hosts.yml`, `.npmrc`...).
  Browser cleaning only touches `Cache`, `Code Cache` and `GPUCache` in the first place. Package caches
  (npm, uv, pip...) and dev build folders hold no logins and are removed whole.
- **P — personal data (default view only).** Old Claude Code conversations and file checkpoints
  (> 30 days) are listed but cannot be ticked until you allow it; they then go to the Recycle Bin.
  Bulk select (`a`) never picks them.

## Categories

| Tab | What | How it is removed |
|---|---|---|
| Dev projects | node_modules, venv, Rust target, .NET bin/obj, __pycache__, .next... | permanently (reinstall/rebuild) |
| Tool caches | npm, pnpm, yarn, bun, pip, uv, cargo, NuGet, Gradle, Maven, Go, Playwright... | permanently (downloaded again) |
| AI caches | Electron caches of Claude Desktop, VS Code, Cursor, Windsurf...; Claude Code debug logs; Hugging Face, Ollama and LM Studio models, one row per model | permanently; old Claude chats are personal (key P, Recycle Bin); a model is removed only when you tick it, and Hugging Face models outside your user folder are view-only |
| Temp & system | %TEMP% entries untouched for 7 days, VS Code's downloaded update (any age, only while VS Code is closed), crash dumps, browser caches, Recycle Bin; Docker build cache, dangling images and stopped containers; the disk file of a WSL distro | permanently; Docker through its own `prune` commands (volumes are never touched); a WSL disk file is compacted (fstrim, WSL shut down, then compact, with administrator rights) and refused while a distro is running; newer %TEMP% entries (with the largest named), pagefile, Docker Desktop's disk file and Windows Update are view-only |
| Duplicates | identical files ≥ 1 MB in Documents, Downloads, Desktop, Pictures, Videos, Music, OneDrive; files a sync program keeps online only are skipped, so nothing is downloaded | Recycle Bin; one copy of each group is always kept |
| RAM | memory-heavy apps grouped by name, forgotten/duplicate dev servers with the ports they listen on (Windows), WSL | `taskkill /T` per item you tick |
| Whole disk | what fills the disk that holds your profile: large folders and files, including Windows, installed programs and app data, with a hint for each; what cannot be read is a row of its own | view only |

### How the numbers are counted

- "Can be freed" and "view only" cover only the disk of the meter at the top. Items on another drive
  (a WSL disk file or a model folder on `E:`) are marked with the drive and summed separately. RAM
  is never part of a disk total.
- uv and pnpm share files between their cache and your projects through hard links. Such a file is
  counted only when deleting the item removes its last name, and the note says how much is shared.
  Files under 16 KB are not checked for this.
- The rows of "Whole disk" do not overlap and add up to the used space. It is scanned when you open
  it, not with every scan.

## Safety

- Scanning is read-only. Nothing is removed until you tick it and confirm with `Y`.
- Dev folders are recognised by a marker (package.json, Cargo.toml, pyvenv.cfg, *.csproj...), never by name alone.
- Junctions/symlinks are never followed. A folder that holds the marker file
  `_DATA-ON-SSD.offloaded-to-ssd.txt` (its contents were moved to another disk and only a
  skeleton is left) is skipped with everything under it.
- Right before removal every path is checked again: marker still present, not a link, inside the
  user profile, not used by a running process. Duplicates must be unchanged since the scan.
- When files of an item being deleted cannot be removed because a program has them open, the
  rest still goes and the result names the program under the item: `↳ left: ... (1 file(s) open
  in Google Chrome (PID 884))` (Windows, through the Restart Manager, no administrator rights).
  Browsers keep most of their cache deletable, so usually only a file or two stays. Items moved
  to the Recycle Bin are not covered.
- Items inside hidden tool folders (`~\.something`) are marked ⚠ and never bulk-selected.
- Processes are matched by PID **and** start time; rebroom's own terminal/shell chain and system processes are never offered.
- Every action is logged to `%LOCALAPPDATA%\rebroom\rebroom-YYYY-MM-DD.log`.

## Build

Uses the GNU Rust toolchain (pinned in `rust-toolchain.toml`; MSVC build tools are not needed).
`parking_lot` is held at 0.12.3 in `Cargo.lock` because newer versions need `dlltool`.

```
cargo build --release
copy target\release\rebroom.exe %LOCALAPPDATA%\Programs\rebroom\
```

Linux binary, cross-built on Windows (static musl, no C toolchain needed):

```
rustup target add x86_64-unknown-linux-musl
set CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
cargo build --release --target x86_64-unknown-linux-musl
```

Tests on a synthetic tree (never the real profile). Build one with `tests\make-fake-home.ps1 -Root
<dir>\fakehome` on Windows or `sh tests/make-fake-home.sh <dir>/fakehome` on Linux:

```
rebroom scan --home <dir>                 scan a fake profile
rebroom scan --home <dir> --auto-delete   clean everything found in it
rebroom --render-test [--home <dir>]      draw every screen into an in-memory terminal
```

`tests/smoke.ps1 -Exe <rebroom> -Root <dir>/fakehome -Lang en|vi` does all of this in one go (Windows
PowerShell or `pwsh`) and checks on disk what was removed and what was kept.

### Release

CI runs the tests and the smoke test on Windows and Linux for every push. To release, set the version
in both `Cargo.toml` files, run `cargo build`, commit, and push a tag with the same version
(`v0.1.0-beta.1`). The `Release` workflow then also tests on macOS and creates a **draft** release with
the archives and `SHA256SUMS`; publish it by hand. After changing dependencies, run
`python scripts/third-party-notices.py`.

## Interface

Category sidebar on the left (doubles as the overview: size per category, total, scan state), one list
panel with a detail area under a thin rule, and a status line (safe defaults · selection) plus the six most
used keys. Colors live in one `theme` module and only reinforce what layout and weight already say.
Below 100 columns the sidebar is hidden and the panel title becomes `‹ 1/7 Category ›`.

Keys move between categories with ←→ (the sidebar title shows the hint) and between rows with ↑↓;
only the list ever has the focus, so space and d always act on what is highlighted. The mouse picks a
category or a row, ticks a row when the mark is clicked, and scrolls with the wheel. It never answers
the clean or safe-default dialogs: those take the keyboard only, so a stray click cannot confirm
anything. While the mouse is on, Shift+drag selects text to copy.

The disk and RAM meters turn yellow, then red with the word "low": disk under 20% / 10% free or
under 20 GB / 10 GB, RAM under 25% / 10% available. On a narrow terminal the bars are dropped before
the labels and numbers.

## Privacy

No telemetry and no network access: rebroom has no networking code or HTTP dependency. It only runs
local programs: the tools it reports on (`wsl`, `docker`, `ollama`, `powershell` for VHDX
compaction), the system's own helpers (`schtasks` and `conhost` for the scheduled check,
`powershell` for its notification, `notify-send` / `osascript` / `kill` / `pkill` elsewhere), and
writes only to its log folder: the log, the scan cache, `undo.tsv` and `notify-last.txt`.
[PRIVACY.md](PRIVACY.md) has the details, including what `docker` and `ollama` may connect to.

## Contributing

Bug reports and missing caches are welcome; code changes are not accepted for now. See
[CONTRIBUTING.md](CONTRIBUTING.md).

## License

GPL-3.0-or-later. See `LICENSE`; the libraries in the binaries are listed in
`THIRD-PARTY-NOTICES.txt`. Every source file and test script carries an SPDX header.
