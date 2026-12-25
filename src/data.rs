//! Reads the system on its own thread, so the window never waits for it.

use crate::plat;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use sysinfo::{Components, Disks, Networks, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind, Users};

pub const HISTORY: usize = 60;

#[derive(Clone, Default)]
pub struct Proc {
    pub pid: u32,
    pub parent: Option<u32>,
    pub started: u64,
    pub name: String,
    pub path: String,
    pub command: String,
    pub user: String,
    pub status: String,
    /// percent of the whole processor, like Windows shows it
    pub cpu: f32,
    pub mem: u64,
    /// bytes per second
    pub disk: f64,
    pub gpu: f32,
    pub is_app: bool,
}

#[derive(Clone, Default)]
pub struct Device {
    pub key: String,
    pub title: String,
    pub sub: String,
    /// percent, or bytes per second for network
    pub history: VecDeque<f32>,
    pub percent: bool,
    pub stats: Vec<(String, String)>,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub procs: Vec<Proc>,
    pub devices: Vec<Device>,
    pub cores: Vec<f32>,
    pub cpu: f32,
    pub mem_percent: f32,
    /// bytes per second, all drives
    pub disk_total: f64,
    pub gpu_percent: Option<f32>,
    /// FloppaOS Game Mode: the game it is on for
    pub game_mode: Option<String>,
}

pub struct Shared {
    pub snap: Mutex<Arc<Snapshot>>,
    /// milliseconds between readings, 0 = paused
    pub every_ms: AtomicU64,
}

pub fn bytes(b: f64) -> String {
    const K: f64 = 1024.0;
    if b >= K * K * K * K {
        format!("{:.1} TB", b / K / K / K / K)
    } else if b >= K * K * K {
        format!("{:.1} GB", b / K / K / K)
    } else if b >= K * K {
        format!("{:.1} MB", b / K / K)
    } else {
        format!("{:.0} KB", b / K)
    }
}

fn push(h: &mut HashMap<String, VecDeque<f32>>, key: &str, v: f32) -> VecDeque<f32> {
    let q = h.entry(key.to_string()).or_insert_with(|| std::iter::repeat(0.0).take(HISTORY).collect());
    q.push_back(v);
    while q.len() > HISTORY {
        q.pop_front();
    }
    q.clone()
}

/// Linux cuts process names at 15 letters: take the program file's name then.
fn full_name(p: &sysinfo::Process) -> String {
    let short = p.name().to_string_lossy().into_owned();
    match p.exe().and_then(|e| e.file_name()).map(|f| f.to_string_lossy().into_owned()) {
        Some(full) if short.len() >= 15 && full.starts_with(&short) => full,
        _ => short,
    }
}

pub fn start(wake: impl Fn() + Send + 'static) -> Arc<Shared> {
    let shared = Arc::new(Shared { snap: Mutex::new(Arc::new(Snapshot::default())), every_ms: AtomicU64::new(1000) });
    let out = shared.clone();
    std::thread::spawn(move || {
        let mut sys = System::new();
        let mut disks = Disks::new_with_refreshed_list();
        let mut nets = Networks::new_with_refreshed_list();
        let mut temps = Components::new_with_refreshed_list();
        let users = Users::new_with_refreshed_list();
        let mut gpu = plat::Gpu::new();
        let mut hist: HashMap<String, VecDeque<f32>> = HashMap::new();
        let kind = ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_disk_usage()
            .with_user(UpdateKind::OnlyIfNotSet)
            .with_exe(UpdateKind::OnlyIfNotSet)
            .with_cmd(UpdateKind::OnlyIfNotSet);
        let mut last = Instant::now();
        let mut first = true;
        let mut early = false;
        loop {
            let every = out.every_ms.load(Ordering::Relaxed);
            let due = first || early || (every > 0 && last.elapsed() >= Duration::from_millis(every));
            if !due {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            let secs = last.elapsed().as_secs_f64().max(0.2);

            last = Instant::now();
            early = false;
            sys.refresh_cpu_all();
            sys.refresh_memory();
            sys.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
            disks.refresh(true);
            nets.refresh(true);
            temps.refresh(true);
            let cores_n = sys.cpus().len().max(1) as f32;
            let apps = plat::app_pids();
            let (cards, gpu_by_pid) = gpu.read();
            let mut procs = Vec::with_capacity(sys.processes().len());
            let mut threads = 0usize;
            for (pid, p) in sys.processes() {
                // Linux lists every thread as its own entry
                if p.thread_kind().is_some() {
                    continue;
                }
                threads += p.tasks().map(|t| t.len()).unwrap_or(0);
                let pid = pid.as_u32();
                let d = p.disk_usage();
                procs.push(Proc {
                    pid,
                    started: p.start_time(),
                    parent: p.parent().map(|x| x.as_u32()),
                    name: full_name(p),
                    path: p.exe().map(|e| e.display().to_string()).unwrap_or_default(),
                    command: p.cmd().iter().map(|c| c.to_string_lossy()).collect::<Vec<_>>().join(" "),
                    user: p.user_id().and_then(|u| users.get_user_by_id(u)).map(|u| u.name().to_string()).unwrap_or_default(),
                    status: match p.status() {
                        sysinfo::ProcessStatus::Stop => "Suspended".into(),
                        sysinfo::ProcessStatus::Zombie => "Zombie".into(),
                        _ => String::new(),
                    },
                    cpu: p.cpu_usage() / cores_n,
                    mem: plat::private_memory(pid).unwrap_or(p.memory()),
                    disk: (d.read_bytes + d.written_bytes) as f64 / secs,
                    gpu: gpu_by_pid.get(&pid).copied().unwrap_or(0.0).min(100.0),
                    is_app: apps.contains(&pid),
                });
            }

            let cpu = sys.global_cpu_usage();
            let total = sys.total_memory().max(1);
            let used = total.saturating_sub(sys.available_memory());
            let mem_percent = used as f32 / total as f32 * 100.0;
            let mut devices = Vec::new();

            let brand = sys.cpus().first().map(|c| c.brand().trim().to_string()).unwrap_or_default();
            let up = System::uptime();
            let mut stats = vec![
                ("Utilization".to_string(), format!("{cpu:.0}%")),
                ("Speed".into(), format!("{:.2} GHz", sys.cpus().iter().map(|c| c.frequency()).max().unwrap_or(0) as f64 / 1000.0)),
                ("Processes".into(), procs.len().to_string()),
            ];
            if threads > 0 {
                stats.push(("Threads".into(), threads.to_string()));
            }
            stats.push(("Up time".into(), format!("{}:{:02}:{:02}:{:02}", up / 86400, up / 3600 % 24, up / 60 % 60, up % 60)));
            stats.push(("Cores".into(), System::physical_core_count().map(|n| n.to_string()).unwrap_or_default()));
            stats.push(("Logical processors".into(), sys.cpus().len().to_string()));
            let hot = temps
                .iter()
                .filter(|c| {
                    let l = c.label().to_ascii_lowercase();
                    l.contains("tctl") || l.contains("k10temp") || l.contains("coretemp") || l.contains("package")
                })
                .filter_map(|c| c.temperature())
                .fold(None, |a: Option<f32>, b| Some(a.map_or(b, |a| a.max(b))));
            if let Some(t) = hot {
                stats.push(("Temperature".into(), format!("{t:.0} °C")));
            }
            devices.push(Device { key: "cpu".into(), title: "CPU".into(), sub: brand, history: push(&mut hist, "cpu", cpu), percent: true, stats });

            devices.push(Device {
                key: "mem".into(),
                title: "Memory".into(),
                sub: format!("{} / {} ({mem_percent:.0}%)", bytes(used as f64), bytes(total as f64)),
                history: push(&mut hist, "mem", mem_percent),
                percent: true,
                stats: vec![
                    ("In use".into(), bytes(used as f64)),
                    ("Available".into(), bytes(sys.available_memory() as f64)),
                    ("Total".into(), bytes(total as f64)),
                    ("Swap used".into(), bytes(sys.used_swap() as f64)),
                    ("Swap total".into(), bytes(sys.total_swap() as f64)),
                ],
            });

            let mut disk_total = 0.0f64;
            let mut seen = std::collections::HashSet::new();
            for d in disks.iter() {
                let name = d.name().to_string_lossy().into_owned();
                let mount = d.mount_point().display().to_string();
                // one card per drive: Linux mounts the same one many times
                let id = if cfg!(windows) { mount.clone() } else { name.clone() };
                if d.total_space() == 0 || start_partition(&mount) || (!cfg!(windows) && !name.starts_with("/dev/")) || !seen.insert(id.clone()) {
                    continue;
                }
                let u = d.usage();
                let read = u.read_bytes as f64 / secs;
                let write = u.written_bytes as f64 / secs;
                disk_total += read + write;
                let key = format!("disk:{id}");
                devices.push(Device {
                    history: push(&mut hist, &key, (read + write) as f32),
                    key,
                    title: format!("Disk ({})", mount.trim_end_matches('\\')),
                    sub: format!("{:?}", d.kind()).replace("Unknown(-1)", "Drive"),
                    percent: false,
                    stats: vec![
                        ("Read speed".into(), format!("{}/s", bytes(read))),
                        ("Write speed".into(), format!("{}/s", bytes(write))),
                        ("Capacity".into(), bytes(d.total_space() as f64)),
                        ("Free".into(), bytes(d.available_space() as f64)),
                        ("File system".into(), d.file_system().to_string_lossy().into_owned()),
                    ],
                });
            }

            let mut names: Vec<_> = nets.iter().filter(|(n, d)| n.as_str() != "lo" && !n.contains("Loopback") && d.total_received() > 0).collect();
            names.sort_by_key(|(n, _)| n.to_string());
            for (name, d) in names {
                let down = d.received() as f64 / secs;
                let upl = d.transmitted() as f64 / secs;
                let key = format!("net:{name}");
                let mut stats = vec![
                    ("Receive".to_string(), format!("{}/s", bytes(down))),
                    ("Send".into(), format!("{}/s", bytes(upl))),
                    ("Received in total".into(), bytes(d.total_received() as f64)),
                    ("Sent in total".into(), bytes(d.total_transmitted() as f64)),
                ];
                for ip in d.ip_networks().iter().take(3) {
                    stats.push(("Address".into(), ip.addr.to_string()));
                }
                devices.push(Device { history: push(&mut hist, &key, (down + upl) as f32), key, title: name.to_string(), sub: "Network".into(), percent: false, stats });
            }

            let mut gpu_percent = None;
            for (i, c) in cards.iter().enumerate() {
                gpu_percent = Some(gpu_percent.unwrap_or(0.0f32).max(c.usage));
                let key = format!("gpu:{i}");
                let mut stats = vec![("Utilization".to_string(), format!("{:.0}%", c.usage))];
                if let Some(u) = c.mem_used {
                    stats.push(("Dedicated memory used".into(), bytes(u as f64)));
                }
                if let Some(t) = c.mem_total {
                    stats.push(("Dedicated memory".into(), bytes(t as f64)));
                }
                if let Some(t) = c.temp {
                    stats.push(("Temperature".into(), format!("{t:.0} °C")));
                }
                devices.push(Device { history: push(&mut hist, &key, c.usage), key, title: format!("GPU {i}"), sub: c.name.clone(), percent: true, stats });
            }

            let snap = Snapshot {
                procs,
                devices,
                cores: sys.cpus().iter().map(|c| c.cpu_usage()).collect(),
                cpu,
                mem_percent,
                disk_total,
                gpu_percent,
                game_mode: if cfg!(windows) { None } else { std::fs::read_to_string("/run/floppaos-gamemode/status").ok().and_then(|t| game_of(&t)) },
            };
            *out.snap.lock().unwrap() = Arc::new(snap);
            wake();
            // the first reading has no "since last time" yet: take the second one soon
            if first {
                first = false;
                std::thread::sleep(Duration::from_millis(500));
                early = true;
            }
        }
    });
    shared
}

/// The game in Game Mode's status line, {"game":"THE FINALS",...}; None while it waits.
fn game_of(status: &str) -> Option<String> {
    let rest = status.split_once("\"game\":\"")?.1;
    let mut out = String::new();
    let mut c = rest.chars();
    loop {
        match c.next()? {
            '"' => return Some(out),
            '\\' => out.push(c.next()?),
            x => out.push(x),
        }
    }
}

/// The small partition the PC starts from: part of a drive, not a drive someone wants to watch.
fn start_partition(mount: &str) -> bool {
    matches!(mount, "/boot" | "/boot/efi" | "/efi")
}

#[cfg(test)]
#[test]
fn game_mode_status() {
    assert_eq!(game_of("{\"game\":\"A \\\"B\\\"\",\"power\":true}").as_deref(), Some("A \"B\""));
    assert_eq!(game_of("{\"game\":null,\"power\":false}"), None);
}
#[test]
fn start_partition_is_no_disk() {
    assert!(start_partition("/boot/efi") && !start_partition("/") && !start_partition("/mnt/boot") && !start_partition("C:\\"));
}
