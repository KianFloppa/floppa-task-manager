//! The tray icon, in its own process without any window.

use std::process::{Child, Command};
use std::sync::Mutex;

static WINDOW: Mutex<Option<Child>> = Mutex::new(None);

fn open(page: usize) {
    if crate::plat::focus_running() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let mut w = WINDOW.lock().unwrap();
    if let Some(c) = w.as_mut() {
        if matches!(c.try_wait(), Ok(None)) {
            return;
        }
    }
    *w = Command::new(exe).arg("--page").arg(page.to_string()).spawn().ok();
}

/// Starts the tray process if there is none yet (a second one exits by itself).
pub fn ensure() {
    if let Ok(exe) = std::env::current_exe() {
        if let Ok(mut c) = Command::new(exe).arg("--tray").spawn() {
            std::thread::spawn(move || c.wait());
        }
    }
}

fn pixels() -> Option<Vec<u8>> {
    let img = image::load_from_memory(crate::ICON_PNG).ok()?.to_rgba8();
    Some(image::imageops::resize(&img, 32, 32, image::imageops::FilterType::Lanczos3).into_raw())
}

#[cfg(windows)]
pub fn run() {
    use crate::traymenu::Item;
    use std::sync::Arc;
    use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;

    let name: Vec<u16> = "Local\\FloppaTaskManagerTray\0".encode_utf16().collect();
    unsafe {
        CreateMutexW(std::ptr::null(), 0, name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }
    }
    let Some(icon) = pixels().and_then(|p| tray_icon::Icon::from_rgba(p, 32, 32).ok()) else { return };
    TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| match e {
        TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } => open(0),
        TrayIconEvent::Click { button: MouseButton::Right, button_state: MouseButtonState::Up, position, .. } => {
            let items = vec![
                Item { label: "Show Floppa Task Manager".into(), line_above: false },
                Item { label: "Performance".into(), line_above: false },
                Item { label: "Exit".into(), line_above: true },
            ];
            crate::traymenu::show(
                position.x as i32,
                position.y as i32,
                items,
                Arc::new(|i| match i {
                    0 => open(0),
                    1 => open(1),
                    _ => std::process::exit(0),
                }),
            );
        }
        _ => {}
    }));
    let Ok(_tray) = TrayIconBuilder::new().with_icon(icon).with_tooltip(crate::NAME).build() else { return };
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(target_os = "linux")]
struct Tray;

#[cfg(target_os = "linux")]
impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "floppa-task-manager".into()
    }
    fn title(&self) -> String {
        crate::NAME.into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        let Some(mut p) = pixels() else { return Vec::new() };
        // RGBA to the ARGB the tray wants
        for px in p.chunks_exact_mut(4) {
            px.rotate_right(1);
        }
        vec![ksni::Icon { width: 32, height: 32, data: p }]
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        open(0);
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};
        let item = |label: &str, f: fn()| -> MenuItem<Self> { StandardItem { label: label.into(), activate: Box::new(move |_| f()), ..Default::default() }.into() };
        vec![
            item("Show Floppa Task Manager", || open(0)),
            item("Performance", || open(1)),
            MenuItem::Separator,
            item("Exit", || std::process::exit(0)),
        ]
    }
}

#[cfg(target_os = "linux")]
pub fn run() {
    use ksni::blocking::TrayMethods;
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixListener};
    let user = std::env::var("USER").unwrap_or_default();
    let Ok(addr) = SocketAddr::from_abstract_name(format!("floppa-task-manager-tray-{user}")) else { return };
    // held as long as the tray runs; a second tray can't take it
    let Ok(_lock) = UnixListener::bind_addr(&addr) else { return };
    let Ok(_handle) = Tray.spawn() else { return };
    loop {
        std::thread::park();
    }
}
