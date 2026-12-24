use super::{Card, Priority, Service, Startup};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

fn read_u64(p: &Path) -> Option<u64> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

fn pids() -> impl Iterator<Item = u32> {
    fs::read_dir("/proc").into_iter().flatten().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok())
}

/// Programs the desktop started for the user sit in their own "app-*" group.
pub fn app_pids() -> HashSet<u32> {
    pids()
        .filter(|p| {
            fs::read_to_string(format!("/proc/{p}/cgroup")).is_ok_and(|c| c.contains("/app.slice/app-") && !c.contains("autostart"))
        })
        .collect()
}

/// Memory without the shared parts, close to what Windows' column shows.
pub fn private_memory(pid: u32) -> Option<u64> {
    let s = fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let mut it = s.split_whitespace().skip(1);
    let resident: u64 = it.next()?.parse().ok()?;
    let shared: u64 = it.next()?.parse().ok()?;
    Some(resident.saturating_sub(shared) * 4096)
}

pub struct Gpu {
    last: HashMap<u32, u64>,
    at: Instant,
}

impl Gpu {
    pub fn new() -> Gpu {
        Gpu { last: HashMap::new(), at: Instant::now() }
    }

    pub fn read(&mut self) -> (Vec<Card>, HashMap<u32, f32>) {
        let mut cards = Vec::new();
        for i in 0..8 {
            let d = PathBuf::from(format!("/sys/class/drm/card{i}/device"));
            // AMD (and some others) report the load here
            let Some(usage) = read_u64(&d.join("gpu_busy_percent")) else { continue };
            let temp = fs::read_dir(d.join("hwmon")).into_iter().flatten().flatten().find_map(|h| read_u64(&h.path().join("temp1_input"))).map(|t| t as f32 / 1000.0);
            let name = fs::read_to_string(d.join("product_name")).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).unwrap_or_else(|| "Graphics card".into());
            cards.push(Card { name, usage: usage as f32, mem_used: read_u64(&d.join("mem_info_vram_used")), mem_total: read_u64(&d.join("mem_info_vram_total")), temp });
        }
        let mut by_pid = HashMap::new();
        if !cards.is_empty() {
            let secs = self.at.elapsed().as_secs_f64().max(0.1);
            self.at = Instant::now();
            let mut now = HashMap::new();
            for pid in pids() {
                let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
                let mut clients = HashMap::new();
                for fd in fds.flatten() {
                    if !fs::read_link(fd.path()).is_ok_and(|l| l.starts_with("/dev/dri")) {
                        continue;
                    }
                    let Ok(info) = fs::read_to_string(format!("/proc/{pid}/fdinfo/{}", fd.file_name().to_string_lossy())) else { continue };
                    let field = |k: &str| info.lines().find_map(|l| l.strip_prefix(k)).map(|v| v.trim().to_string());
                    let Some(id) = field("drm-client-id:") else { continue };
                    let ns: u64 = info
                        .lines()
                        .filter(|l| l.starts_with("drm-engine-") && !l.starts_with("drm-engine-capacity"))
                        .filter_map(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok())
                        .max()
                        .unwrap_or(0);
                    clients.insert(id, ns);
                }
                if clients.is_empty() {
                    continue;
                }
                let total: u64 = clients.values().sum();
                if let Some(prev) = self.last.get(&pid) {
                    by_pid.insert(pid, (total.saturating_sub(*prev) as f64 / (secs * 1e9) * 100.0) as f32);
                }
                now.insert(pid, total);
            }
            self.last = now;
        }
        (cards, by_pid)
    }
}

fn run(cmd: &str, args: &[&str]) -> Result<(), String> {
    let o = Command::new(cmd).args(args).output().map_err(|e| format!("{cmd}: {e}"))?;
    if o.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&o.stderr).trim().to_string())
    }
}

pub fn kill(pid: u32) -> Result<(), String> {
    run("kill", &["-KILL", &pid.to_string()])
}
pub fn suspend(pid: u32, on: bool) -> Result<(), String> {
    run("kill", &[if on { "-STOP" } else { "-CONT" }, &pid.to_string()])
}
pub fn set_priority(pid: u32, p: Priority) -> Result<(), String> {
    let n = match p {
        Priority::Low => "19",
        Priority::Normal => "0",
        Priority::High => "-5",
    };
    run("renice", &["-n", n, "-p", &pid.to_string()])
}
pub fn open_location(path: &str) {
    if let Some(dir) = Path::new(path).parent() {
        let _ = Command::new("xdg-open").arg(dir).spawn();
    }
}
pub fn run_task(line: &str) -> Result<(), String> {
    Command::new("sh").arg("-c").arg(line).spawn().map(|mut c| {
        std::thread::spawn(move || c.wait());
    }).map_err(|e| e.to_string())
}

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"))
}

pub fn config_dir() -> PathBuf {
    config_home().join("floppa-task-manager")
}

/// Desktop parts say so in their file: hidden from menus, tied to one desktop, or a helper from /usr/lib.
fn is_system(text: &str) -> bool {
    text.lines().any(|l| {
        let l = l.trim();
        l == "NoDisplay=true" || l.starts_with("OnlyShowIn=") || l.starts_with("X-KDE-autostart-phase") || l.starts_with("X-GNOME-Autostart-Phase") || l.starts_with("Exec=/usr/lib")
    })
}

/// Does this entry start on this desktop at all? Others (GNOME's on KDE and so on) are only noise.
fn for_this_desktop(only: &str, not: &str, now: &str) -> bool {
    let has = |list: &str| list.split(';').any(|d| !d.is_empty() && now.split(':').any(|n| n.eq_ignore_ascii_case(d)));
    now.is_empty() || ((only.is_empty() || has(only)) && !has(not))
}

pub fn startup_list() -> Vec<Startup> {
    let user = config_home().join("autostart");
    let shared = PathBuf::from("/etc/xdg/autostart");
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    // the user's file of the same name wins over the system one
    for (dir, source) in [(user, "Your account"), (shared.clone(), "All users")] {
        for e in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let file = e.file_name().to_string_lossy().into_owned();
            if !file.ends_with(".desktop") || !seen.insert(file.clone()) {
                continue;
            }
            let Ok(text) = fs::read_to_string(e.path()) else { continue };
            let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)).unwrap_or("").trim().to_string();
            if !for_this_desktop(&get("OnlyShowIn="), &get("NotShowIn="), &desktop) {
                continue;
            }
            // switching a system entry off puts a copy into the account: it stays a system entry
            let system = shared.join(&file).exists() && is_system(&text);
            let source = if shared.join(&file).exists() { "All users" } else { source };
            out.push(Startup { name: get("Name="), command: get("Exec="), source: source.into(), enabled: get("Hidden=") != "true", id: e.path().display().to_string(), system });
        }
    }
    out.sort_by_key(|s| s.name.to_lowercase());
    out
}

pub fn startup_set(s: &Startup, on: bool) -> Result<(), String> {
    let from = PathBuf::from(&s.id);
    let text = fs::read_to_string(&from).map_err(|e| e.to_string())?;
    let mut lines: Vec<&str> = text.lines().filter(|l| !l.starts_with("Hidden=")).collect();
    let at = lines.iter().position(|l| l.trim() == "[Desktop Entry]").map(|i| i + 1).unwrap_or(0);
    lines.insert(at, if on { "Hidden=false" } else { "Hidden=true" });
    let dir = config_home().join("autostart");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    fs::write(dir.join(from.file_name().ok_or("no file name")?), lines.join("\n") + "\n").map_err(|e| e.to_string())
}

pub fn service_list() -> Vec<Service> {
    let Ok(o) = Command::new("systemctl").args(["list-units", "--type=service", "--all", "--no-pager", "--plain", "--no-legend"]).env("LC_ALL", "C").output() else { return Vec::new() };
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            (f.len() >= 4).then(|| Service { name: f[0].trim_end_matches(".service").into(), state: f[3].into(), running: f[3] == "running", description: f[4..].join(" ") })
        })
        .collect()
}

pub fn service_set(name: &str, start: bool) -> Result<(), String> {
    run("systemctl", &[if start { "start" } else { "stop" }, &format!("{name}.service")])
}

pub fn focus_running() -> bool {
    false
}
pub fn replace_state() -> Option<bool> {
    None
}
pub fn set_replace(_on: bool) -> Result<(), String> {
    Err("Only needed on Windows".into())
}
pub fn request_replace(_on: bool) -> Result<(), String> {
    set_replace(_on)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(pid: u32) -> char {
        fs::read_to_string(format!("/proc/{pid}/stat")).ok().and_then(|s| s.rsplit(") ").next().and_then(|r| r.chars().next())).unwrap_or('-')
    }

    #[test]
    fn suspend_resume_priority_and_end_work() {
        let mut c = Command::new("sleep").arg("30").spawn().unwrap();
        let id = c.id();
        let pause = || std::thread::sleep(std::time::Duration::from_millis(100));
        suspend(id, true).unwrap();
        pause();
        assert_eq!(state(id), 'T');
        suspend(id, false).unwrap();
        pause();
        assert_ne!(state(id), 'T');
        set_priority(id, Priority::Low).unwrap();
        kill(id).unwrap();
        assert!(!c.wait().unwrap().success());
    }

    #[test]
    fn system_entries_are_told_apart() {
        assert!(is_system("[Desktop Entry]\nName=PolicyKit Authentication Agent\nExec=/usr/lib/polkit-kde-authentication-agent-1\n"));
        assert!(!is_system("[Desktop Entry]\nName=Steam\nExec=/usr/bin/steam -silent\n"));
        assert!(for_this_desktop("KDE;", "", "KDE") && !for_this_desktop("GNOME;Unity;", "", "KDE") && !for_this_desktop("", "KDE", "KDE"));
    }

    #[test]
    fn startup_apps_switch_off_and_on() {
        let dir = std::env::temp_dir().join(format!("ftm-test-{}", std::process::id()));
        fs::create_dir_all(dir.join("autostart")).unwrap();
        fs::write(dir.join("autostart/zz-ftm.desktop"), "[Desktop Entry]\nName=FTM test\nExec=true\n").unwrap();
        std::env::set_var("XDG_CONFIG_HOME", &dir);
        let find = || startup_list().into_iter().find(|s| s.name == "FTM test").unwrap();
        startup_set(&find(), false).unwrap();
        assert!(!find().enabled);
        startup_set(&find(), true).unwrap();
        assert!(find().enabled);
        fs::remove_dir_all(dir).unwrap();
    }
}
