//! The window: Windows 11 Task Manager's layout (rail on the left, one page on the right), in true black.

use crate::data::{self, bytes, Device, Proc, Shared, Snapshot};
use crate::plat::{self, Priority, Service, Startup};
use eframe::egui::{self, pos2, vec2, Align2, Color32, CornerRadius, FontId, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

const BG: Color32 = Color32::BLACK;
const RAIL: Color32 = Color32::from_rgb(0x0C, 0x0C, 0x0E);
const LINE: Color32 = Color32::from_rgb(0x24, 0x24, 0x28);
const HOVER: Color32 = Color32::from_rgb(0x1A, 0x1A, 0x1E);
const PICKED: Color32 = Color32::from_rgb(0x2A, 0x1C, 0x18);
const ACCENT: Color32 = Color32::from_rgb(0xE0, 0x6C, 0x4C);
const TEXT: Color32 = Color32::from_rgb(0xE8, 0xE8, 0xE8);
const DIM: Color32 = Color32::from_rgb(0x94, 0x94, 0x9C);
const ROW: f32 = 26.0;

const PAGES: [&str; 7] = ["Processes", "Performance", "Startup apps", "Users", "Details", "Services", "Settings"];

#[derive(Clone, Copy, PartialEq)]
enum Sort {
    Name,
    Cpu,
    Mem,
    Disk,
    Gpu,
    Pid,
    User,
}

#[derive(Clone, Default)]
struct Row {
    label: String,
    status: String,
    depth: u8,
    /// a section title such as "Apps (4)"
    header: bool,
    /// Some(open) when the row can be folded out
    fold: Option<bool>,
    key: String,
    pids: Vec<u32>,
    path: String,
    command: String,
    user: String,
    cpu: f32,
    mem: u64,
    disk: f64,
    gpu: f32,
}

impl Row {
    fn of(p: &Proc) -> Row {
        Row { label: p.name.clone(), status: p.status.clone(), key: format!("p{}", p.pid), pids: vec![p.pid], path: p.path.clone(), command: p.command.clone(), user: p.user.clone(), cpu: p.cpu, mem: p.mem, disk: p.disk, gpu: p.gpu, ..Row::default() }
    }
    fn sum(label: String, key: String, list: &[&Proc]) -> Row {
        let mut r = Row { label, key, ..Row::default() };
        for p in list {
            r.pids.push(p.pid);
            r.cpu += p.cpu;
            r.mem += p.mem;
            r.disk += p.disk;
            r.gpu = (r.gpu + p.gpu).min(100.0);
        }
        r.path = list.first().map(|p| p.path.clone()).unwrap_or_default();
        r
    }
}

fn sort_rows(rows: &mut [Row], by: Sort, desc: bool) {
    rows.sort_by(|a, b| {
        let o = match by {
            Sort::Name => a.label.to_lowercase().cmp(&b.label.to_lowercase()),
            Sort::Cpu => a.cpu.total_cmp(&b.cpu),
            Sort::Mem => a.mem.cmp(&b.mem),
            Sort::Disk => a.disk.total_cmp(&b.disk),
            Sort::Gpu => a.gpu.total_cmp(&b.gpu),
            Sort::Pid => a.pids.first().cmp(&b.pids.first()),
            Sort::User => a.user.cmp(&b.user),
        };
        let o = if desc { o.reverse() } else { o };
        o.then_with(|| a.key.cmp(&b.key))
    });
}

/// Processes of the same name become one row that folds out, as on Windows.
fn grouped(list: &[&Proc], prefix: &str, depth: u8, open: &HashSet<String>, by: Sort, desc: bool) -> Vec<Row> {
    let mut names: BTreeMap<&str, Vec<&Proc>> = BTreeMap::new();
    for p in list {
        names.entry(p.name.as_str()).or_default().push(p);
    }
    let mut heads: Vec<Row> = names
        .iter()
        .map(|(n, l)| {
            let mut r = if l.len() == 1 { Row::of(l[0]) } else { Row::sum(format!("{n} ({})", l.len()), format!("{prefix}{n}"), l) };
            if l.len() > 1 {
                r.fold = Some(open.contains(&r.key));
            }
            r.depth = depth;
            r
        })
        .collect();
    sort_rows(&mut heads, by, desc);
    let mut out = Vec::new();
    for h in heads {
        let unfolded = h.fold == Some(true);
        let pids = h.pids.clone();
        out.push(h);
        if unfolded {
            let mut kids: Vec<Row> = list.iter().filter(|p| pids.contains(&p.pid)).map(|p| Row { depth: depth + 1, ..Row::of(p) }).collect();
            sort_rows(&mut kids, by, desc);
            out.extend(kids);
        }
    }
    out
}

/// The process and everything it started.
fn tree(snap: &Snapshot, root: &[u32]) -> Vec<u32> {
    let mut out: Vec<u32> = root.to_vec();
    let mut i = 0;
    while i < out.len() {
        let p = out[i];
        // Windows reuses numbers: a "child" older than its parent is not one
        let born = snap.procs.iter().find(|x| x.pid == p).map_or(0, |x| x.started);
        for c in snap.procs.iter().filter(|c| c.parent == Some(p) && c.started >= born) {
            if !out.contains(&c.pid) {
                out.push(c.pid);
            }
        }
        i += 1;
    }
    out
}

pub struct App {
    shared: Arc<Shared>,
    page: usize,
    search: String,
    sort: Sort,
    desc: bool,
    open: HashSet<String>,
    selected: Option<String>,
    selected_pids: Vec<u32>,
    device: usize,
    per_core: bool,
    startup: Vec<Startup>,
    services: Arc<Mutex<Vec<Service>>>,
    loaded: Option<usize>,
    message: Arc<Mutex<String>>,
    new_task: Option<String>,
    speed: u64,
    /// keeps the order while the mouse rests on the list, so the row you aim for doesn't jump away
    hold_order: bool,
    order: Vec<String>,
    hovering: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, page: usize) -> App {
        let ctx = cc.egui_ctx.clone();
        fonts(&ctx);
        ctx.set_theme(egui::Theme::Dark);
        ctx.all_styles_mut(|s| {
            let v = &mut s.visuals;
            v.panel_fill = BG;
            v.window_fill = RAIL;
            v.extreme_bg_color = RAIL;
            v.override_text_color = Some(TEXT);
            v.selection.bg_fill = PICKED;
            v.selection.stroke = Stroke::new(1.0, ACCENT);
            v.widgets.inactive.weak_bg_fill = Color32::from_rgb(0x17, 0x17, 0x1A);
            v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x26, 0x26, 0x2A);
            s.spacing.button_padding = vec2(12.0, 6.0);
        });
        crate::tray::ensure();
        let wake = ctx.clone();
        let shared = data::start(move || wake.request_repaint());
        App {
            shared,
            page: page.min(PAGES.len() - 1),
            search: String::new(),
            sort: Sort::Name,
            desc: false,
            open: HashSet::new(),
            selected: None,
            selected_pids: Vec::new(),
            device: 0,
            per_core: false,
            startup: Vec::new(),
            services: Arc::default(),
            loaded: None,
            message: Arc::default(),
            new_task: None,
            speed: 1000,
            hold_order: true,
            order: Vec::new(),
            hovering: false,
        }
    }

    fn say(&self, m: impl Into<String>) {
        *self.message.lock().unwrap() = m.into();
    }

    fn report(&self, results: Vec<Result<(), String>>, ok: &str) {
        match results.iter().find_map(|r| r.as_ref().err()) {
            Some(e) => self.say(format!("Couldn't do that: {e}")),
            None => self.say(ok),
        }
    }

    fn load_page(&mut self, ctx: &egui::Context) {
        if self.loaded == Some(self.page) {
            return;
        }
        self.loaded = Some(self.page);
        self.selected = None;
        self.selected_pids.clear();
        self.order.clear();
        self.say("");
        match self.page {
            2 => self.startup = plat::startup_list(),
            5 => self.refresh_services(ctx),
            _ => {}
        }
    }

    fn refresh_services(&self, ctx: &egui::Context) {
        let (out, ctx) = (self.services.clone(), ctx.clone());
        std::thread::spawn(move || {
            *out.lock().unwrap() = plat::service_list();
            ctx.request_repaint();
        });
    }

    fn matches(&self, p: &Proc) -> bool {
        let q = self.search.trim().to_lowercase();
        q.is_empty() || p.name.to_lowercase().contains(&q) || p.pid.to_string() == q || p.user.to_lowercase().contains(&q) || p.command.to_lowercase().contains(&q)
    }

    fn rail(&mut self, ui: &mut Ui) {
        ui.add_space(8.0);
        for (i, name) in PAGES.iter().enumerate() {
            if i == PAGES.len() - 1 {
                ui.add_space((ui.available_height() - 40.0).max(0.0));
            }
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 36.0), Sense::click());
            let on = self.page == i;
            if on || resp.hovered() {
                ui.painter().rect_filled(r.shrink2(vec2(6.0, 2.0)), 5.0, HOVER);
            }
            if on {
                ui.painter().rect_filled(Rect::from_min_size(pos2(r.left() + 6.0, r.center().y - 8.0), vec2(3.0, 16.0)), 2.0, ACCENT);
            }
            icon(ui.painter(), i, pos2(r.left() + 28.0, r.center().y), if on { TEXT } else { DIM });
            ui.painter().text(pos2(r.left() + 48.0, r.center().y), Align2::LEFT_CENTER, *name, FontId::proportional(14.0), TEXT);
            if resp.clicked() {
                self.page = i;
            }
        }
    }

    /// Title, search and the buttons for the selected row.
    fn bar(&mut self, ui: &mut Ui, snap: &Snapshot) {
        ui.horizontal(|ui| {
            ui.label(RichText::new(PAGES[self.page]).size(19.0).strong());
            ui.add_space(16.0);
            if matches!(self.page, 0 | 3 | 4 | 5) {
                ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Search name, PID or user").desired_width(230.0));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let has = !self.selected_pids.is_empty();
                if matches!(self.page, 0 | 3 | 4) {
                    if ui.add_enabled(has, egui::Button::new("End task")).clicked() {
                        let r = self.selected_pids.iter().map(|p| plat::kill(*p)).collect();
                        self.report(r, "Ended");
                    }
                    if ui.add_enabled(has, egui::Button::new("End tree")).on_hover_text("End it and everything it started").clicked() {
                        let r = tree(snap, &self.selected_pids).iter().rev().map(|p| plat::kill(*p)).collect();
                        self.report(r, "Ended the whole tree");
                    }
                    if ui.add_enabled(has, egui::Button::new("Efficiency mode")).clicked() {
                        let r = self.selected_pids.iter().map(|p| plat::set_priority(*p, Priority::Low)).collect();
                        self.report(r, "Runs at low priority now");
                    }
                }
                if self.page == 5 {
                    let name = self.selected.clone();
                    for (label, start) in [("Stop", false), ("Start", true)] {
                        if ui.add_enabled(name.is_some(), egui::Button::new(label)).clicked() {
                            let r = plat::service_set(name.as_deref().unwrap_or(""), start);
                            self.report(vec![r], "Done");
                            self.refresh_services(ui.ctx());
                        }
                    }
                }
                if ui.button("Run new task").clicked() {
                    self.new_task = Some(String::new());
                }
            });
        });
    }

    /// The table used by Processes, Users and Details.
    fn table(&mut self, ui: &mut Ui, snap: &Snapshot, mut rows: Vec<Row>, details: bool) {
        if self.hold_order && self.hovering && !self.order.is_empty() {
            let at: std::collections::HashMap<&str, usize> = self.order.iter().enumerate().map(|(i, k)| (k.as_str(), i)).collect();
            rows.sort_by_key(|r| at.get(r.key.as_str()).copied().unwrap_or(usize::MAX));
        } else {
            self.order = rows.iter().map(|r| r.key.clone()).collect();
        }
        // a row that is gone must not stay the target of the buttons: its number can be given to a new process
        if self.selected.as_ref().is_some_and(|k| !rows.iter().any(|r| &r.key == k)) {
            self.selected = None;
            self.selected_pids.clear();
        }
        let pct = |v: f32| format!("{v:.0}%");
        let gpu = snap.gpu_percent;
        let columns: Vec<(&str, String, Sort, f32)> = if details {
            vec![("PID", String::new(), Sort::Pid, 70.0), ("User", String::new(), Sort::User, 110.0), ("CPU", String::new(), Sort::Cpu, 64.0), ("Memory", String::new(), Sort::Mem, 92.0)]
        } else {
            let mut c = vec![("CPU", pct(snap.cpu), Sort::Cpu, 72.0), ("Memory", pct(snap.mem_percent), Sort::Mem, 96.0), ("Disk", format!("{:.1} MB/s", snap.disk_total / 1048576.0), Sort::Disk, 96.0)];
            if let Some(g) = gpu {
                c.push(("GPU", pct(g), Sort::Gpu, 72.0));
            }
            c
        };
        let numbers: f32 = columns.iter().map(|c| c.3).sum();
        let width = ui.available_width() - 12.0;
        let name_w = if details { 250.0 } else { (width - numbers).max(220.0) };

        // header
        let (head, _) = ui.allocate_exact_size(vec2(width, 40.0), Sense::hover());
        let cell = |ui: &mut Ui, app: &mut App, r: Rect, title: &str, top: &str, s: Sort, right: bool| {
            let resp = ui.interact(r, ui.scope_id().with(("head", title)), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(r, 3.0, HOVER);
            }
            let (x, a) = if right { (r.right() - 8.0, Align2::RIGHT_CENTER) } else { (r.left() + 8.0, Align2::LEFT_CENTER) };
            ui.painter().text(pos2(x, r.top() + 11.0), a, top, FontId::proportional(14.0), TEXT);
            let arrow = app.sort == s;
            ui.painter().text(pos2(x, r.bottom() - 10.0), a, title, FontId::proportional(12.0), if arrow { ACCENT } else { DIM });
            if resp.clicked() {
                if app.sort == s {
                    app.desc = !app.desc;
                } else {
                    app.sort = s;
                    app.desc = !matches!(s, Sort::Name | Sort::Pid | Sort::User);
                }
                app.order.clear();
            }
        };
        let mut x = head.left();
        cell(ui, self, Rect::from_min_size(pos2(x, head.top()), vec2(name_w, 40.0)), "Name", "", Sort::Name, false);
        x += name_w;
        for (title, top, s, w) in &columns {
            cell(ui, self, Rect::from_min_size(pos2(x, head.top()), vec2(*w, 40.0)), title, top, *s, true);
            x += w;
        }
        if details {
            ui.painter().text(pos2(x + 12.0, head.bottom() - 10.0), Align2::LEFT_CENTER, "Command line", FontId::proportional(12.0), DIM);
        }
        ui.painter().hline(head.x_range(), head.bottom(), Stroke::new(1.0, LINE));

        let total_mem = snap.procs.iter().map(|p| p.mem).sum::<u64>().max(1);
        let out = egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, ROW, rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for row in &rows[range] {
                let (r, resp) = ui.allocate_exact_size(vec2(width, ROW), Sense::click());
                if row.header {
                    ui.painter().text(pos2(r.left() + 8.0, r.center().y), Align2::LEFT_CENTER, &row.label, FontId::proportional(14.0), ACCENT);
                    continue;
                }
                let on = self.selected.as_deref() == Some(row.key.as_str());
                if on {
                    ui.painter().rect_filled(r, 3.0, PICKED);
                    // the group's members change from one reading to the next
                    self.selected_pids = row.pids.clone();
                } else if resp.hovered() {
                    ui.painter().rect_filled(r, 3.0, HOVER);
                }
                let left = r.left() + 8.0 + row.depth as f32 * 20.0;
                if let Some(open) = row.fold {
                    let c = pos2(left + 4.0, r.center().y);
                    let pts = if open { [c + vec2(-4.0, -2.0), c + vec2(0.0, 3.0), c + vec2(4.0, -2.0)] } else { [c + vec2(-2.0, -4.0), c + vec2(3.0, 0.0), c + vec2(-2.0, 4.0)] };
                    ui.painter().add(egui::Shape::line(pts.to_vec(), Stroke::new(1.5, DIM)));
                }
                let name_clip = Rect::from_min_max(r.min, pos2(r.left() + name_w - 6.0, r.bottom()));
                let painter = ui.painter().with_clip_rect(name_clip.intersect(ui.clip_rect()));
                let label = if row.status.is_empty() { row.label.clone() } else { format!("{}   {}", row.label, row.status) };
                painter.text(pos2(left + 16.0, r.center().y), Align2::LEFT_CENTER, label, FontId::proportional(13.5), TEXT);
                let mut x = r.left() + name_w;
                for (_, _, s, w) in &columns {
                    let (text, heat) = match s {
                        Sort::Cpu => (format!("{:.1}%", row.cpu), row.cpu / 30.0),
                        Sort::Mem => (bytes(row.mem as f64), row.mem as f32 / total_mem as f32 * 5.0),
                        Sort::Disk => (format!("{:.1} MB/s", row.disk / 1048576.0), (row.disk / 20_000_000.0) as f32),
                        Sort::Gpu => (format!("{:.1}%", row.gpu), row.gpu / 30.0),
                        Sort::Pid => (row.pids.first().map(|p| p.to_string()).unwrap_or_default(), 0.0),
                        Sort::User => (row.user.clone(), 0.0),
                        Sort::Name => (String::new(), 0.0),
                    };
                    let c = Rect::from_min_size(pos2(x, r.top()), vec2(*w, ROW));
                    if !details {
                        ui.painter().rect_filled(c.shrink2(vec2(1.0, 0.5)), 0.0, ACCENT.gamma_multiply(0.06 + 0.5 * heat.clamp(0.0, 1.0)));
                    }
                    ui.painter().with_clip_rect(c.intersect(ui.clip_rect())).text(pos2(c.right() - 8.0, c.center().y), Align2::RIGHT_CENTER, text, FontId::proportional(13.0), TEXT);
                    x += w;
                }
                if details {
                    let c = Rect::from_min_max(pos2(x + 12.0, r.top()), r.max);
                    ui.painter().with_clip_rect(c.intersect(ui.clip_rect())).text(pos2(c.left(), c.center().y), Align2::LEFT_CENTER, &row.command, FontId::proportional(12.5), DIM);
                }
                if resp.clicked() {
                    // a click on the arrow only folds
                    let on_arrow = resp.interact_pointer_pos().is_some_and(|p| p.x < left + 16.0);
                    if row.fold.is_some() && on_arrow {
                        if !self.open.remove(&row.key) {
                            self.open.insert(row.key.clone());
                        }
                        self.order.clear();
                    } else {
                        self.selected = Some(row.key.clone());
                        self.selected_pids = row.pids.clone();
                    }
                }
                if resp.double_clicked() && row.fold.is_some() {
                    if !self.open.remove(&row.key) {
                        self.open.insert(row.key.clone());
                    }
                    self.order.clear();
                }
                if resp.secondary_clicked() {
                    self.selected = Some(row.key.clone());
                    self.selected_pids = row.pids.clone();
                }
                resp.context_menu(|ui| self.row_menu(ui, snap, row));
            }
        });
        self.hovering = ui.rect_contains_pointer(out.inner_rect);
    }

    fn row_menu(&mut self, ui: &mut Ui, snap: &Snapshot, row: &Row) {
        ui.set_min_width(190.0);
        if ui.button("End task").clicked() {
            let r = row.pids.iter().map(|p| plat::kill(*p)).collect();
            self.report(r, "Ended");
            ui.close();
        }
        if ui.button("End process tree").clicked() {
            let r = tree(snap, &row.pids).iter().rev().map(|p| plat::kill(*p)).collect();
            self.report(r, "Ended the whole tree");
            ui.close();
        }
        for (label, on) in [("Suspend", true), ("Resume", false)] {
            if ui.button(label).clicked() {
                let r = row.pids.iter().map(|p| plat::suspend(*p, on)).collect();
                self.report(r, if on { "Suspended" } else { "Resumed" });
                ui.close();
            }
        }
        ui.menu_button("Set priority", |ui| {
            for (label, p) in [("Low (efficiency mode)", Priority::Low), ("Normal", Priority::Normal), ("High", Priority::High)] {
                if ui.button(label).clicked() {
                    let r = row.pids.iter().map(|x| plat::set_priority(*x, p)).collect();
                    self.report(r, "Priority changed");
                    ui.close();
                }
            }
        });
        ui.separator();
        if ui.add_enabled(!row.path.is_empty(), egui::Button::new("Open file location")).clicked() {
            plat::open_location(&row.path);
            ui.close();
        }
        if ui.button("Copy path").clicked() {
            ui.ctx().copy_text(row.path.clone());
            ui.close();
        }
    }

    fn processes(&mut self, ui: &mut Ui, snap: &Snapshot) {
        let shown: Vec<&Proc> = snap.procs.iter().filter(|p| self.matches(p)).collect();
        let (apps, rest): (Vec<&Proc>, Vec<&Proc>) = shown.into_iter().partition(|p| p.is_app);
        let mut rows = Vec::new();
        for (title, prefix, list) in [("Apps", "a:", apps), ("Background processes", "b:", rest)] {
            if list.is_empty() {
                continue;
            }
            rows.push(Row { header: true, label: format!("{title} ({})", list.len()), key: title.into(), ..Row::default() });
            rows.extend(grouped(&list, prefix, 0, &self.open, self.sort, self.desc));
        }
        self.table(ui, snap, rows, false);
    }

    fn users(&mut self, ui: &mut Ui, snap: &Snapshot) {
        let mut by: BTreeMap<&str, Vec<&Proc>> = BTreeMap::new();
        for p in snap.procs.iter().filter(|p| self.matches(p) && !p.user.is_empty()) {
            by.entry(&p.user).or_default().push(p);
        }
        let mut rows = Vec::new();
        for (user, list) in by {
            let key = format!("u:{user}");
            let mut head = Row::sum(format!("{user} ({})", list.len()), key.clone(), &list);
            head.fold = Some(self.open.contains(&key));
            // ending a whole user at once is not a button here
            head.pids.clear();
            rows.push(head);
            if self.open.contains(&key) {
                rows.extend(grouped(&list, &key, 1, &self.open, self.sort, self.desc));
            }
        }
        self.table(ui, snap, rows, false);
    }

    fn details(&mut self, ui: &mut Ui, snap: &Snapshot) {
        let mut rows: Vec<Row> = snap.procs.iter().filter(|p| self.matches(p)).map(Row::of).collect();
        sort_rows(&mut rows, self.sort, self.desc);
        self.table(ui, snap, rows, true);
    }

    fn performance(&mut self, ui: &mut Ui, snap: &Snapshot) {
        if snap.devices.is_empty() {
            return;
        }
        self.device = self.device.min(snap.devices.len() - 1);
        egui::Panel::left("devices").resizable(false).exact_size(230.0).frame(egui::Frame::new()).show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                for (i, d) in snap.devices.iter().enumerate() {
                    let (r, resp) = ui.allocate_exact_size(vec2(220.0, 58.0), Sense::click());
                    if i == self.device {
                        ui.painter().rect_filled(r, 5.0, PICKED);
                    } else if resp.hovered() {
                        ui.painter().rect_filled(r, 5.0, HOVER);
                    }
                    graph(ui.painter(), Rect::from_min_size(r.min + vec2(8.0, 9.0), vec2(64.0, 40.0)), d);
                    let p = ui.painter().with_clip_rect(r.intersect(ui.clip_rect()));
                    p.text(r.min + vec2(82.0, 19.0), Align2::LEFT_CENTER, &d.title, FontId::proportional(14.5), TEXT);
                    let now = d.history.back().copied().unwrap_or(0.0);
                    let small = if d.percent { format!("{now:.0}%") } else { format!("{}/s", bytes(now as f64)) };
                    p.text(r.min + vec2(82.0, 39.0), Align2::LEFT_CENTER, small, FontId::proportional(12.5), DIM);
                    if resp.clicked() {
                        self.device = i;
                    }
                }
            });
        });
        let d = &snap.devices[self.device];
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(&d.title).size(24.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(RichText::new(&d.sub).color(DIM)));
            });
            if d.key == "cpu" {
                ui.checkbox(&mut self.per_core, "Show every logical processor");
            }
            let h = (ui.available_height() - 170.0).max(180.0);
            let (area, _) = ui.allocate_exact_size(vec2(ui.available_width() - 8.0, h), Sense::hover());
            if d.key == "cpu" && self.per_core {
                let n = snap.cores.len().max(1);
                let cols = (n as f32).sqrt().ceil() as usize;
                let lines = n.div_ceil(cols);
                let size = vec2(area.width() / cols as f32, area.height() / lines as f32);
                for (i, c) in snap.cores.iter().enumerate() {
                    let r = Rect::from_min_size(area.min + vec2((i % cols) as f32 * size.x, (i / cols) as f32 * size.y), size).shrink(2.0);
                    ui.painter().rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.0, LINE), StrokeKind::Inside);
                    let fill = Rect::from_min_max(pos2(r.left(), r.bottom() - r.height() * c / 100.0), r.max);
                    ui.painter().rect_filled(fill, 0.0, ACCENT.gamma_multiply(0.45));
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, format!("{c:.0}%"), FontId::proportional(13.0), TEXT);
                }
            } else {
                graph(ui.painter(), area, d);
            }
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(28.0, 10.0);
                for (k, v) in &d.stats {
                    ui.vertical(|ui| {
                        ui.label(RichText::new(k).color(DIM).size(12.0));
                        ui.label(RichText::new(v).size(18.0));
                    });
                }
            });
        });
    }

    fn startup_page(&mut self, ui: &mut Ui) {
        let mut change = None;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            egui::Grid::new("startup").striped(true).num_columns(4).spacing(vec2(24.0, 10.0)).show(ui, |ui| {
                for h in ["Name", "From", "Status", "Command"] {
                    ui.label(RichText::new(h).color(DIM));
                }
                ui.end_row();
                for (i, s) in self.startup.iter().enumerate() {
                    ui.label(&s.name);
                    ui.label(&s.source);
                    if ui.button(if s.enabled { "Enabled" } else { "Disabled" }).on_hover_text("Click to switch").clicked() {
                        change = Some(i);
                    }
                    ui.add(egui::Label::new(RichText::new(&s.command).color(DIM)).truncate());
                    ui.end_row();
                }
            });
        });
        if let Some(i) = change {
            let s = self.startup[i].clone();
            let r = plat::startup_set(&s, !s.enabled);
            self.report(vec![r], "Changed");
            self.startup = plat::startup_list();
        }
    }

    fn services_page(&mut self, ui: &mut Ui) {
        let q = self.search.trim().to_lowercase();
        let list: Vec<Service> = self.services.lock().unwrap().iter().filter(|s| q.is_empty() || s.name.to_lowercase().contains(&q) || s.description.to_lowercase().contains(&q)).cloned().collect();
        let width = ui.available_width() - 12.0;
        egui::ScrollArea::vertical().auto_shrink([false, false]).show_rows(ui, ROW, list.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for s in &list[range] {
                let (r, resp) = ui.allocate_exact_size(vec2(width, ROW), Sense::click());
                if self.selected.as_deref() == Some(s.name.as_str()) {
                    ui.painter().rect_filled(r, 3.0, PICKED);
                } else if resp.hovered() {
                    ui.painter().rect_filled(r, 3.0, HOVER);
                }
                let at = |x: f32, w: f32, t: &str, c: Color32| {
                    let cell = Rect::from_min_size(pos2(r.left() + x, r.top()), vec2(w - 8.0, ROW));
                    ui.painter().with_clip_rect(cell.intersect(ui.clip_rect())).text(pos2(cell.left() + 8.0, cell.center().y), Align2::LEFT_CENTER, t, FontId::proportional(13.0), c);
                };
                at(0.0, 260.0, &s.name, TEXT);
                at(260.0, 90.0, &s.state, if s.running { ACCENT } else { DIM });
                at(350.0, width - 350.0, &s.description, DIM);
                if resp.clicked() {
                    self.selected = Some(s.name.clone());
                }
            }
        });
    }

    fn settings(&mut self, ui: &mut Ui) {
        ui.label(RichText::new("Update speed").color(DIM));
        ui.horizontal(|ui| {
            for (label, ms) in [("High", 500), ("Normal", 1000), ("Low", 4000), ("Paused", 0)] {
                if ui.selectable_label(self.speed == ms, label).clicked() {
                    self.speed = ms;
                    self.shared.every_ms.store(ms, Ordering::Relaxed);
                }
            }
        });
        ui.add_space(14.0);
        ui.checkbox(&mut self.hold_order, "Keep rows in place while the mouse is on the list");
        if let Some(on) = plat::replace_state() {
            ui.add_space(18.0);
            ui.label(RichText::new("Windows Task Manager").color(DIM));
            ui.label(if on { "Ctrl+Shift+Esc opens Floppa Task Manager." } else { "Ctrl+Shift+Esc opens Windows' own Task Manager." });
            if ui.button(if on { "Give it back to Windows" } else { "Replace Windows Task Manager" }).clicked() {
                let r = plat::request_replace(!on);
                self.report(vec![r], "Asked Windows. The line above updates once it is done.");
            }
        }
        ui.add_space(18.0);
        ui.label(RichText::new(format!("Floppa Task Manager {}", crate::VERSION)).color(DIM));
    }
}

/// The system's own UI font where it exists.
fn fonts(ctx: &egui::Context) {
    let files: &[&str] = if cfg!(windows) {
        &["C:\\Windows\\Fonts\\segoeui.ttf"]
    } else {
        &["/usr/share/fonts/noto/NotoSans-Regular.ttf", "/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf"]
    };
    if let Some(bytes) = files.iter().find_map(|f| std::fs::read(f).ok()) {
        let mut d = egui::FontDefinitions::default();
        d.font_data.insert("ui".into(), Arc::new(egui::FontData::from_owned(bytes)));
        d.families.get_mut(&egui::FontFamily::Proportional).unwrap().insert(0, "ui".into());
        ctx.set_fonts(d);
    }
}

fn graph(p: &egui::Painter, r: Rect, d: &Device) {
    p.rect_stroke(r, CornerRadius::ZERO, Stroke::new(1.0, LINE), StrokeKind::Inside);
    let top = if d.percent { 100.0 } else { d.history.iter().fold(100.0 * 1024.0, |a: f32, b| a.max(*b)) * 1.1 };
    let step = r.width() / (data::HISTORY - 1) as f32;
    let pts: Vec<egui::Pos2> = d.history.iter().enumerate().map(|(i, v)| pos2(r.left() + i as f32 * step, r.bottom() - (v / top).clamp(0.0, 1.0) * (r.height() - 2.0) - 1.0)).collect();
    for w in pts.windows(2) {
        p.add(egui::Shape::convex_polygon(vec![w[0], w[1], pos2(w[1].x, r.bottom()), pos2(w[0].x, r.bottom())], ACCENT.gamma_multiply(0.14), Stroke::NONE));
    }
    p.add(egui::Shape::line(pts, Stroke::new(1.5, ACCENT)));
}

/// Rail icons drawn with lines, so they look the same everywhere.
fn icon(p: &egui::Painter, i: usize, c: egui::Pos2, col: Color32) {
    let s = Stroke::new(1.5, col);
    let line = |a: (f32, f32), b: (f32, f32)| {
        p.line_segment([c + vec2(a.0, a.1), c + vec2(b.0, b.1)], s);
    };
    let square = |x: f32, y: f32, w: f32, h: f32| {
        p.rect_stroke(Rect::from_min_size(c + vec2(x, y), vec2(w, h)), 1.0, s, StrokeKind::Middle);
    };
    match i {
        0 => {
            for (x, y) in [(-7.0, -7.0), (1.0, -7.0), (-7.0, 1.0), (1.0, 1.0)] {
                square(x, y, 6.0, 6.0);
            }
        }
        1 => {
            for w in [(-8.0, 1.0), (-4.0, 1.0), (-1.0, -6.0), (2.0, 6.0), (5.0, -1.0), (8.0, -1.0)].windows(2) {
                line(w[0], w[1]);
            }
        }
        2 => {
            p.circle_stroke(c, 7.0, s);
            line((0.0, -9.0), (0.0, -1.0));
        }
        3 => {
            p.circle_stroke(c + vec2(0.0, -4.0), 3.5, s);
            line((-7.0, 8.0), (-4.0, 2.0));
            line((-4.0, 2.0), (4.0, 2.0));
            line((4.0, 2.0), (7.0, 8.0));
        }
        4 => {
            for y in [-6.0, 0.0, 6.0] {
                line((-7.0, y), (7.0, y));
            }
        }
        5 => {
            square(-7.0, -3.0, 14.0, 10.0);
            square(-3.0, -7.0, 6.0, 4.0);
        }
        _ => {
            p.circle_stroke(c, 3.0, s);
            for k in 0..8 {
                let a = k as f32 * std::f32::consts::FRAC_PI_4;
                line((a.cos() * 5.5, a.sin() * 5.5), (a.cos() * 8.0, a.sin() * 8.0));
            }
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, root: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = root.ctx().clone();
        self.load_page(&ctx);
        let snap = self.shared.snap.lock().unwrap().clone();
        egui::Panel::left("rail").resizable(false).exact_size(178.0).frame(egui::Frame::new().fill(RAIL)).show(root, |ui| self.rail(ui));
        let message = self.message.lock().unwrap().clone();
        if !message.is_empty() {
            egui::Panel::bottom("msg").frame(egui::Frame::new().fill(RAIL).inner_margin(8)).show(root, |ui| ui.label(message));
        }
        egui::CentralPanel::default().frame(egui::Frame::new().fill(BG).inner_margin(12)).show(root, |ui| {
            self.bar(ui, &snap);
            ui.add_space(8.0);
            match self.page {
                0 => self.processes(ui, &snap),
                1 => self.performance(ui, &snap),
                2 => self.startup_page(ui),
                3 => self.users(ui, &snap),
                4 => self.details(ui, &snap),
                5 => self.services_page(ui),
                _ => self.settings(ui),
            }
        });
        let mut close = false;
        if let Some(line) = &mut self.new_task {
            let mut run = None;
            egui::Window::new("Run new task").collapsible(false).resizable(false).anchor(Align2::CENTER_CENTER, [0.0, 0.0]).show(&ctx, |ui| {
                let e = ui.add(egui::TextEdit::singleline(line).hint_text("Program or command").desired_width(360.0));
                e.request_focus();
                ui.horizontal(|ui| {
                    if ui.button("OK").clicked() || ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        run = Some(line.trim().to_string());
                    }
                    if ui.button("Cancel").clicked() || ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                        close = true;
                    }
                });
            });
            if let Some(l) = run.filter(|l| !l.is_empty()) {
                let r = plat::run_task(&l);
                self.report(vec![r], "Started");
                close = true;
            }
        }
        if close {
            self.new_task = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(pid: u32, parent: u32, started: u64, name: &str) -> Proc {
        Proc { pid, parent: Some(parent), started, name: name.into(), cpu: 1.0, ..Proc::default() }
    }

    #[test]
    fn tree_takes_children_and_skips_reused_numbers() {
        let snap = Snapshot { procs: vec![p(10, 1, 5, "a"), p(11, 10, 6, "b"), p(12, 11, 7, "c"), p(13, 10, 1, "old")], ..Snapshot::default() };
        assert_eq!(tree(&snap, &[10]), vec![10, 11, 12]);
    }

    #[test]
    fn same_names_become_one_row() {
        let (a, b) = (p(1, 0, 0, "x"), p(2, 0, 0, "x"));
        let rows = grouped(&[&a, &b], "a:", 0, &HashSet::new(), Sort::Cpu, true);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "x (2)");
        assert_eq!(rows[0].cpu, 2.0);
    }
}
