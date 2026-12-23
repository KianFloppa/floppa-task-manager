# Floppa Task Manager

A free task manager for **Windows and Linux**, written in Rust: the Windows 11 layout on both, in true black.

**Website and download:** https://floppataskmanager.pages.dev

## Features
- Processes: apps and background processes, grouped by name, with CPU, memory, disk and GPU
- Performance: processor (also per core), memory, drives, network, graphics card
- End task, end process tree, suspend, resume, priority, efficiency mode, open file location, run new task
- Startup apps, users, details, services
- Rows stay in place while the mouse is on the list
- Tray icon in its own small process without a window
- Windows: can replace Windows Task Manager (Ctrl+Shift+Esc), and give it back

Not there yet: app history, network use per program, program icons.

## How it is built
| File | What it does |
|---|---|
| `src/app.rs` | the window and all pages |
| `src/data.rs` | reads the system on its own thread |
| `src/plat/windows.rs`, `src/plat/linux.rs` | everything that differs between the systems |
| `src/tray.rs`, `src/traymenu.rs` | the tray icon and its menu |
| `tools/build_site.py` | the website (into `site/`) |

Linux specifics: the graphics card load is read from AMD's sysfs files; services use `systemctl`; startup apps are the
desktop's autostart entries; "Apps" are what the desktop started in an `app-*` group. The tray menu on Linux is drawn
by the desktop itself.

Windows specifics: GPU numbers come from the performance counters; replacing Task Manager sets the
`Image File Execution Options\taskmgr.exe` `Debugger` value and keeps a copy in Program Files.

## Build
    cargo build --release

`release.sh` builds both downloads and the website. Cloudflare Pages publishes `site/` from the `main` branch.

## License
MIT
