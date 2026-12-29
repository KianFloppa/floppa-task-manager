//! Floppa Task Manager: the same task manager on Windows and Linux.
//!
//! Two small roles from one file: the window, and (`--tray`) a tray icon that draws nothing and so costs almost
//! no memory. Closing the window ends the window's process completely.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod data;
mod plat;
#[cfg(windows)]
#[allow(dead_code)]
mod traymenu;
mod tray;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const ICON_PNG: &[u8] = include_bytes!("../assets/icon256.png");
pub const NAME: &str = "Floppa Task Manager";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut page = 0;
    // Windows passes the path of taskmgr.exe when we stand in for it: anything unknown is ignored
    for (i, a) in args.iter().enumerate() {
        match a.as_str() {
            "--version" => return println!("{NAME} {VERSION}"),
            "--tray" => return tray::run(),
            "--replace-on" => std::process::exit(plat::set_replace(true).is_err() as i32),
            "--replace-off" => std::process::exit(plat::set_replace(false).is_err() as i32),
            "--page" => page = args.get(i + 1).and_then(|p| p.parse().ok()).unwrap_or(0),
            _ => {}
        }
    }
    if plat::focus_running() {
        return;
    }
    let icon = image::load_from_memory(ICON_PNG)
        .ok()
        .map(|i| i.to_rgba8())
        .map(|i| std::sync::Arc::new(eframe::egui::IconData { width: i.width(), height: i.height(), rgba: i.into_raw() }));
    let mut vp = eframe::egui::ViewportBuilder::default()
        .with_title(NAME)
        .with_app_id("floppa-task-manager")
        .with_inner_size([1100.0, 700.0])
        .with_min_inner_size([760.0, 460.0]);
    if let Some(i) = icon {
        vp = vp.with_icon(i);
    }
    let options = eframe::NativeOptions { viewport: vp, ..Default::default() };
    if let Err(e) = floppa_window::open(NAME, options, Box::new(move |cc| Ok(Box::new(app::App::new(cc, page))))) {
        eprintln!("{NAME} couldn't start: {e}");
        std::process::exit(1);
    }
}
