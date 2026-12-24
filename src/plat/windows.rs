use super::{Card, Priority, Service, Startup};
use std::collections::{HashMap, HashSet};
use std::os::windows::process::CommandExt;
use std::process::Command;
use windows_sys::Win32::Foundation::{CloseHandle, HWND, LPARAM};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Performance::*;
use windows_sys::Win32::System::Services::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;
use winreg::enums::*;
use winreg::{RegKey, RegValue};

const NO_WINDOW: u32 = 0x0800_0000;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn from_wide(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, n) })
}

fn last_error() -> String {
    std::io::Error::last_os_error().to_string()
}

/// Processes that own a window you can see: Windows calls those "Apps".
pub fn app_pids() -> HashSet<u32> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> i32 {
        unsafe {
            if IsWindowVisible(h) != 0 && GetWindow(h, GW_OWNER).is_null() && GetWindowTextLengthW(h) > 0 && GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0 {
                let mut pid = 0;
                GetWindowThreadProcessId(h, &mut pid);
                (*(lp as *mut HashSet<u32>)).insert(pid);
            }
        }
        1
    }
    let mut set = HashSet::new();
    unsafe { EnumWindows(Some(each), &mut set as *mut _ as LPARAM) };
    set
}

pub fn private_memory(_pid: u32) -> Option<u64> {
    None
}

/// The graphics card counters Windows' own Task Manager reads.
pub struct Gpu {
    query: PDH_HQUERY,
    engines: PDH_HCOUNTER,
    memory: PDH_HCOUNTER,
}

impl Gpu {
    pub fn new() -> Gpu {
        let mut g = Gpu { query: std::ptr::null_mut(), engines: std::ptr::null_mut(), memory: std::ptr::null_mut() };
        unsafe {
            if PdhOpenQueryW(std::ptr::null(), 0, &mut g.query) == 0 {
                PdhAddEnglishCounterW(g.query, wide("\\GPU Engine(*)\\Utilization Percentage").as_ptr(), 0, &mut g.engines);
                PdhAddEnglishCounterW(g.query, wide("\\GPU Adapter Memory(*)\\Dedicated Usage").as_ptr(), 0, &mut g.memory);
                PdhCollectQueryData(g.query);
            }
        }
        g
    }

    fn values(counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
        unsafe {
            let (mut size, mut count) = (0u32, 0u32);
            PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, std::ptr::null_mut());
            if size == 0 {
                return Vec::new();
            }
            // u64 backing keeps the items aligned
            let mut buf = vec![0u64; size as usize / 8 + 1];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, items) != 0 {
                return Vec::new();
            }
            std::slice::from_raw_parts(items, count as usize).iter().map(|i| (from_wide(i.szName), i.FmtValue.Anonymous.doubleValue)).collect()
        }
    }

    pub fn read(&mut self) -> (Vec<Card>, HashMap<u32, f32>) {
        if self.query.is_null() || unsafe { PdhCollectQueryData(self.query) } != 0 {
            return (Vec::new(), HashMap::new());
        }
        // names look like "pid_1234_luid_..._engtype_3D": a process or card is as busy as its busiest engine type
        let mut per_pid: HashMap<(u32, String), f64> = HashMap::new();
        let mut per_type: HashMap<String, f64> = HashMap::new();
        for (name, v) in Self::values(self.engines) {
            let kind = name.split("engtype_").nth(1).unwrap_or("").to_string();
            let pid: u32 = name.strip_prefix("pid_").and_then(|r| r.split('_').next()).and_then(|p| p.parse().ok()).unwrap_or(0);
            *per_pid.entry((pid, kind.clone())).or_default() += v;
            *per_type.entry(kind).or_default() += v;
        }
        let mut by_pid: HashMap<u32, f32> = HashMap::new();
        for ((pid, _), v) in per_pid {
            let e = by_pid.entry(pid).or_default();
            *e = e.max(v as f32);
        }
        let mem = Self::values(self.memory);
        if mem.is_empty() && per_type.is_empty() {
            return (Vec::new(), by_pid);
        }
        let card = Card {
            name: "Graphics card".into(),
            usage: per_type.values().fold(0.0f64, |a, b| a.max(*b)).min(100.0) as f32,
            mem_used: Some(mem.iter().map(|m| m.1).sum::<f64>() as u64),
            mem_total: None,
            temp: None,
        };
        (vec![card], by_pid)
    }
}

fn with_process(pid: u32, access: u32, f: impl FnOnce(windows_sys::Win32::Foundation::HANDLE) -> bool) -> Result<(), String> {
    unsafe {
        let h = OpenProcess(access, 0, pid);
        if h.is_null() {
            return Err(last_error());
        }
        let ok = f(h);
        let err = last_error();
        CloseHandle(h);
        if ok { Ok(()) } else { Err(err) }
    }
}

pub fn kill(pid: u32) -> Result<(), String> {
    // ending one of these crashes or signs out Windows
    const VITAL: [&str; 7] = ["smss.exe", "csrss.exe", "wininit.exe", "services.exe", "lsass.exe", "winlogon.exe", "System"];
    let mut sys = sysinfo::System::new();
    let id = sysinfo::Pid::from_u32(pid);
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[id]), true);
    if pid <= 4 || sys.process(id).is_some_and(|p| VITAL.iter().any(|v| p.name().eq_ignore_ascii_case(v))) {
        return Err("Windows needs this process to run".into());
    }
    with_process(pid, PROCESS_TERMINATE, |h| unsafe { TerminateProcess(h, 1) != 0 })
}

pub fn suspend(pid: u32, on: bool) -> Result<(), String> {
    with_process(pid, PROCESS_SUSPEND_RESUME, |h| unsafe {
        let ntdll = GetModuleHandleW(wide("ntdll.dll").as_ptr());
        let name: &[u8] = if on { b"NtSuspendProcess\0" } else { b"NtResumeProcess\0" };
        match GetProcAddress(ntdll, name.as_ptr()) {
            Some(f) => {
                let f: unsafe extern "system" fn(windows_sys::Win32::Foundation::HANDLE) -> i32 = std::mem::transmute(f);
                f(h) >= 0
            }
            None => false,
        }
    })
}

/// Low also turns on Windows' efficiency mode (power throttling).
pub fn set_priority(pid: u32, p: Priority) -> Result<(), String> {
    with_process(pid, PROCESS_SET_INFORMATION, |h| unsafe {
        let class = match p {
            Priority::Low => IDLE_PRIORITY_CLASS,
            Priority::Normal => NORMAL_PRIORITY_CLASS,
            Priority::High => HIGH_PRIORITY_CLASS,
        };
        let on = if p == Priority::Low { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 };
        let t = PROCESS_POWER_THROTTLING_STATE { Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION, ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED, StateMask: on };
        SetProcessInformation(h, ProcessPowerThrottling, &t as *const _ as _, std::mem::size_of_val(&t) as u32);
        SetPriorityClass(h, class) != 0
    })
}

pub fn open_location(path: &str) {
    let _ = Command::new("explorer.exe").raw_arg(format!("/select,\"{path}\"")).spawn();
}

pub fn run_task(line: &str) -> Result<(), String> {
    Command::new("cmd").raw_arg(format!("/c start \"\" {line}")).creation_flags(NO_WINDOW).spawn().map(|_| ()).map_err(|e| e.to_string())
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";

fn hive(user: bool) -> RegKey {
    RegKey::predef(if user { HKEY_CURRENT_USER } else { HKEY_LOCAL_MACHINE })
}

/// Windows remembers "disabled" as a value whose first byte is odd.
fn enabled(user: bool, list: &str, name: &str) -> bool {
    hive(user)
        .open_subkey(format!("{APPROVED}\\{list}"))
        .and_then(|k| k.get_raw_value(name))
        .map(|v| v.bytes.first().is_none_or(|b| b & 1 == 0))
        .unwrap_or(true)
}

pub fn config_dir() -> std::path::PathBuf {
    std::env::var_os("APPDATA").map(std::path::PathBuf::from).unwrap_or_default().join("Floppa Task Manager")
}

/// Programs from the Windows folder (such as the security icon) are parts of the system.
fn in_windows(command: &str) -> bool {
    let c = command.trim_start_matches('"').to_lowercase();
    c.starts_with("%windir%") || c.starts_with("%systemroot%") || c.starts_with(&format!("{}\\", std::env::var("SystemRoot").unwrap_or(r"C:\Windows".into()).to_lowercase()))
}

pub fn startup_list() -> Vec<Startup> {
    let mut out = Vec::new();
    for (user, source) in [(true, "Your account"), (false, "All users")] {
        if let Ok(k) = hive(user).open_subkey(RUN) {
            for (name, _) in k.enum_values().flatten() {
                let command: String = k.get_value(&name).unwrap_or_default();
                out.push(Startup { enabled: enabled(user, "Run", &name), id: format!("{}|Run|{name}", user as u8), name, system: in_windows(&command), command, source: source.into() });
            }
        }
        let base = std::env::var_os(if user { "APPDATA" } else { "PROGRAMDATA" }).map(std::path::PathBuf::from).unwrap_or_default();
        let dir = base.join(r"Microsoft\Windows\Start Menu\Programs\Startup");
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            if file.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            let name = file.trim_end_matches(".lnk").to_string();
            out.push(Startup { enabled: enabled(user, "StartupFolder", &file), id: format!("{}|StartupFolder|{file}", user as u8), name, command: e.path().display().to_string(), source: source.into(), system: false });
        }
    }
    out.sort_by_key(|s| s.name.to_lowercase());
    out
}

pub fn startup_set(s: &Startup, on: bool) -> Result<(), String> {
    let mut p = s.id.splitn(3, '|');
    let (Some(user), Some(list), Some(name)) = (p.next(), p.next(), p.next()) else { return Err("unknown entry".into()) };
    let (k, _) = hive(user == "1").create_subkey(format!("{APPROVED}\\{list}")).map_err(|_| "Needs administrator rights".to_string())?;
    let mut bytes = vec![0u8; 12];
    bytes[0] = if on { 2 } else { 3 };
    k.set_raw_value(name, &RegValue { vtype: REG_BINARY, bytes: bytes.into() }).map_err(|e| e.to_string())
}

pub fn service_list() -> Vec<Service> {
    let mut out = Vec::new();
    unsafe {
        let m = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ENUMERATE_SERVICE);
        if m.is_null() {
            return out;
        }
        let mut buf = vec![0u64; 32 * 1024];
        let mut resume = 0;
        loop {
            let (mut need, mut count) = (0, 0);
            let ok = EnumServicesStatusExW(m, SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_STATE_ALL, buf.as_mut_ptr() as *mut u8, (buf.len() * 8) as u32, &mut need, &mut count, &mut resume, std::ptr::null());
            let items = std::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize);
            for s in items {
                let state = s.ServiceStatusProcess.dwCurrentState;
                let running = state == SERVICE_RUNNING;
                out.push(Service {
                    name: from_wide(s.lpServiceName),
                    description: from_wide(s.lpDisplayName),
                    state: if running { "Running" } else if state == SERVICE_STOPPED { "Stopped" } else { "Changing" }.into(),
                    running,
                });
            }
            // 0 = that was the last page
            if ok != 0 || count == 0 {
                break;
            }
        }
        CloseServiceHandle(m);
    }
    out.sort_by_key(|s| s.name.to_lowercase());
    out
}

pub fn service_set(name: &str, start: bool) -> Result<(), String> {
    let o = Command::new("sc.exe").args([if start { "start" } else { "stop" }, name]).creation_flags(NO_WINDOW).output().map_err(|e| e.to_string())?;
    if o.status.success() { Ok(()) } else { Err("Windows refused it. Restart as administrator and try again.".into()) }
}

fn is_ours(h: HWND) -> bool {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, &mut pid) };
    let mut name = [0u16; 1024];
    let mut len = name.len() as u32;
    let ok = with_process(pid, PROCESS_QUERY_LIMITED_INFORMATION, |p| unsafe { QueryFullProcessImageNameW(p, 0, name.as_mut_ptr(), &mut len) != 0 });
    pid != std::process::id() && ok.is_ok() && String::from_utf16_lossy(&name[..len as usize]).contains("FloppaTaskManager")
}

/// Brings an already open window to the front instead of opening a second one.
pub fn focus_running() -> bool {
    unsafe {
        // a folder window can have the same title: only our own program counts
        let title = wide(crate::NAME);
        let mut h = FindWindowExW(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null(), title.as_ptr());
        while !h.is_null() && !(IsWindowVisible(h) != 0 && is_ours(h)) {
            h = FindWindowExW(std::ptr::null_mut(), h, std::ptr::null(), title.as_ptr());
        }
        if h.is_null() {
            return false;
        }
        if IsIconic(h) != 0 {
            ShowWindow(h, SW_RESTORE);
        }
        SetForegroundWindow(h);
        true
    }
}

// --- standing in for Windows' Task Manager ---
// The same Windows setting Process Explorer uses: when taskmgr.exe is started, Windows starts our exe instead.

const IFEO: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Image File Execution Options\taskmgr.exe";

fn install_path() -> std::path::PathBuf {
    let base = std::env::var_os("ProgramW6432").or_else(|| std::env::var_os("ProgramFiles")).map(std::path::PathBuf::from).unwrap_or_else(|| r"C:\Program Files".into());
    base.join(r"Floppa Task Manager\FloppaTaskManager.exe")
}

pub fn replace_state() -> Option<bool> {
    let v: String = hive(false).open_subkey(IFEO).and_then(|k| k.get_value("Debugger")).unwrap_or_default();
    Some(v.contains("FloppaTaskManager.exe") && install_path().is_file())
}

/// Needs administrator rights.
pub fn set_replace(on: bool) -> Result<(), String> {
    let e = |e: std::io::Error| e.to_string();
    if on {
        // the copy Windows starts has to sit where only administrators can change it
        let to = install_path();
        let from = std::env::current_exe().map_err(e)?;
        if from != to {
            std::fs::create_dir_all(to.parent().ok_or("no folder")?).map_err(e)?;
            std::fs::copy(&from, &to).map_err(e)?;
        }
        let (k, _) = hive(false).create_subkey(IFEO).map_err(e)?;
        k.set_value("Debugger", &format!("\"{}\"", to.display())).map_err(e)
    } else {
        let k = hive(false).open_subkey_with_flags(IFEO, KEY_READ | KEY_WRITE).map_err(e)?;
        let v: String = k.get_value("Debugger").unwrap_or_default();
        // never remove another program's replacement
        if v.contains("FloppaTaskManager.exe") {
            k.delete_value("Debugger").map_err(e)?;
        }
        Ok(())
    }
}

/// Asks Windows for administrator rights and does it in that second process.
pub fn request_replace(on: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let r = unsafe {
        ShellExecuteW(std::ptr::null_mut(), wide("runas").as_ptr(), wide(&exe.display().to_string()).as_ptr(), wide(if on { "--replace-on" } else { "--replace-off" }).as_ptr(), std::ptr::null(), SW_HIDE)
    };
    if r as usize > 32 { Ok(()) } else { Err("Not changed: administrator rights were not given".into()) }
}
