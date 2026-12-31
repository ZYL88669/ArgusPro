//! On-demand cleanup. Worker results never grant permission to mutate a different target.
use super::*;
use std::{
    path::PathBuf,
    sync::atomic::{AtomicBool, Ordering},
};
use widgets::Tone::{Accent, Plain};
mod disk;
mod memory;
mod outcome;
mod space_view;
mod system_space;
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
enum Kind {
    Cache,
    Delivery,
    Browser,
    Thumb,
    Dev,
    Build,
    Dump,
    Duplicate,
    Installer,
    Backup,
    Driver,
    Leftover,
    Private,
    Project,
    InUse,
    Offline,
    Kept,
    Allowed,
    Downloads,
    Temp,
    Large,
    Bin,
    App,
    System,
    Swap,
    Protected,
}
impl Kind {
    fn group(self) -> usize {
        match self {
            Self::Cache | Self::Delivery | Self::Browser | Self::Thumb | Self::Allowed => 0,
            Self::Downloads
            | Self::Large
            | Self::Bin
            | Self::App
            | Self::Build
            | Self::Dev
            | Self::Dump
            | Self::Duplicate
            | Self::Installer
            | Self::Backup => 1,
            Self::Temp | Self::Driver | Self::Leftover => 2,
            _ => 3,
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Cache => "cache",
            Self::Delivery => "delivery",
            Self::Browser => "browserCache",
            Self::Thumb => "thumbnails",
            Self::Dev => "devCache",
            Self::Build => "intermediate",
            Self::Dump => "reports",
            Self::Duplicate => "duplicate",
            Self::Installer => "installers",
            Self::Backup => "backup",
            Self::Driver => "drivers",
            Self::Leftover => "leftover",
            Self::Private => "privateData",
            Self::Project => "project",
            Self::InUse => "inUse",
            Self::Offline => "offline",
            Self::Kept => "kept",
            Self::Downloads => "downloads",
            Self::Temp => "temp",
            Self::Large => "large",
            Self::Bin => "bin",
            Self::System => "system",
            Self::Swap => "swap",
            Self::Allowed => "allowed",
            Self::App => "app",
            Self::Protected => "protected",
        }
    }
}
#[derive(Clone)]
enum Target {
    File(PathBuf, disk::Stamp),
    Copy(Box<disk::CopyCheck>),
    Bin(char, disk::BinState),
    Delivery,
    Process(memory::App),
    Locked,
    Example,
}
#[derive(Clone)]
struct Entry {
    kind: Kind,
    title: String,
    size: u64,
    target: Target,
}
impl Entry {
    fn locked(kind: Kind, title: String, size: u64) -> Self {
        Self {
            kind,
            title,
            size,
            target: Target::Locked,
        }
    }
}
#[derive(Default)]
struct Scan {
    rows: Vec<Entry>,
    drives: Vec<char>,
    space: (u64, u64),
    skipped: usize,
    seen: HashSet<(u32, u64)>,
    visited: usize,
    offline: usize,
    info: Option<system_space::Info>,
}
fn tr(key: &str) -> String {
    label(&format!("shell.clean.{key}"))
}
fn bytes(v: u64) -> String {
    for (unit, n) in [
        ("TiB", 1u64 << 40),
        ("GiB", 1 << 30),
        ("MiB", 1 << 20),
        ("KiB", 1024),
    ] {
        if v >= n {
            return format!("{:.2} {unit}", v as f64 / n as f64);
        }
    }
    format!("{v} B")
}

use widgets::ButtonExt;
#[derive(Clone)]
enum Dialog {
    Details(Vec<usize>, usize),
    Confirm(Vec<usize>, bool, usize),
    Consent(usize),
    Drives,
    Help,
    Comparison,
    SpaceDetail(usize),
    Outcome(usize),
    Coverage,
    Filter,
    Separate,
}
#[derive(Default)]
pub(super) struct Cleanup {
    memory: bool,
    system: bool,
    excluded: HashSet<usize>,
    filter: Option<usize>,
    folded: [bool; 4],
    outcome: Option<outcome::Report>,
    drive: Option<char>,
    started: bool,
    writing: bool,
    stop: Option<Arc<AtomicBool>>,
    data: Scan,
    selected: HashSet<usize>,
    allowed: HashSet<String>,
    modal: Option<Dialog>,
    message: String,
    sort: Option<bool>,
    limit: usize,
}
impl Cleanup {
    pub(super) fn leave(&mut self) {
        if let Some(stop) = self.stop.take() {
            stop.store(true, Ordering::Relaxed)
        }
        self.started = false;
        self.data = Scan::default();
        self.modal = None;
        self.selected = HashSet::new();
        self.excluded = HashSet::new();
        self.filter = None;
        self.folded = [false; 4];
        self.outcome = None;
        self.allowed = HashSet::new();
        self.message.clear()
    }
    fn busy(&self) -> bool {
        self.writing || self.stop.is_some()
    }
    fn quick(&self) -> Vec<usize> {
        self.data
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, e)| (e.kind.group() == 0 && !self.excluded.contains(&i)).then_some(i))
            .collect()
    }
    pub(super) fn report(&self) -> Value {
        let dialog = match self.modal {
            Some(Dialog::Details(..)) => "details",
            Some(Dialog::Consent(_)) => "consent",
            Some(Dialog::Confirm(_, true, _)) => "force",
            Some(Dialog::Confirm(_, false, _)) => "confirm",
            Some(Dialog::Help) => "help",
            Some(Dialog::SpaceDetail(_)) => "space-detail",
            Some(Dialog::Comparison) => "comparison",
            Some(Dialog::Outcome(_)) => "outcome",
            Some(Dialog::Coverage) => "coverage",
            Some(Dialog::Filter) => "filter",
            Some(Dialog::Separate) => "separate",
            Some(Dialog::Drives) => "drives",
            None => "none",
        };
        json!({"dialog":dialog,"system":self.system,"memory":self.memory,"count":self.data.rows.len(),"selected":self.selected.len(),"quick":self.quick().len(),"modal":self.modal.is_some(),"busy":self.busy(),"drive":self.drive})
    }
    fn toggle(&mut self, ids: &[usize]) {
        let remove = ids.iter().all(|i| self.selected.contains(i));
        for i in ids {
            if self.data.rows.get(*i).is_some_and(|r| r.kind.group() == 1) {
                if remove {
                    self.selected.remove(i);
                } else {
                    self.selected.insert(*i);
                }
            }
        }
    }
}
fn demo(mem: bool) -> Scan {
    let list = if mem {
        vec![
            (Kind::Allowed, "Calculator.exe · PID 4276", 86),
            (Kind::Allowed, "PhotoViewer.exe · PID 6480", 238),
            (Kind::App, "Microsoft Edge · PID 8136", 1650),
            (Kind::App, "Visual Studio Code · PID 3252", 1160),
            (Kind::App, "Notepad++ · PID 7124", 148),
            (Kind::Protected, "explorer.exe · PID 1824", 246),
            (Kind::Protected, "SecurityHealthService.exe · PID 2012", 135),
            (Kind::Protected, "ArgusPro.exe · PID 4216", 94),
        ]
    } else {
        vec![
            (Kind::Cache, r"C:\Demo\D3DSCache\shader.bin", 1280),
            (Kind::Delivery, "Windows", 1920),
            (Kind::Downloads, r"C:\Demo\Downloads\sample.zip", 1250),
            (Kind::Downloads, r"C:\Demo\Downloads\tool.exe", 850),
            (Kind::Temp, r"C:\Demo\Temp\sample.tmp", 150),
            (Kind::Large, r"C:\Demo\archive.iso", 12400),
            (Kind::Bin, "C:", 6400),
            (Kind::System, "WinSxS · Installer", 12860),
            (Kind::Swap, "pagefile.sys · hiberfil.sys", 16800),
        ]
    };
    Scan {
        drives: vec!['C', 'D'],
        space: if mem {
            (32 << 30, 8 << 30)
        } else {
            (512 << 30, 57 << 30)
        },
        rows: list
            .into_iter()
            .map(|(kind, title, mb)| Entry {
                kind,
                title: title.into(),
                size: mb << 20,
                target: if mem && kind != Kind::Protected {
                    Target::Process(memory::App::example(title))
                } else {
                    Target::Example
                },
            })
            .collect(),
        ..Default::default()
    }
}
impl Desktop {
    fn clean_anchor(&self, key: &'static str, btn: impl IntoElement) -> AnyElement {
        if self.options.test {
            div()
                .relative()
                .flex()
                .child(btn)
                .child(super::layout::anchor_probe(key, self.nav.anchors.clone()))
                .into_any_element()
        } else {
            btn.into_any_element()
        }
    }
    fn browsers_idle(&self) -> bool {
        // Reuse the existing sampler. Missing snapshots never qualify for automatic browser cleanup.
        self.snapshot.as_ref().is_some_and(|s| {
            !s.processes.is_empty()
                && s.processes.iter().all(|p| {
                    !["msedge.exe", "chrome.exe", "msedge", "chrome"]
                        .iter()
                        .any(|exe| p.name.eq_ignore_ascii_case(exe))
                })
        })
    }
    fn clean_demo(&self) -> bool {
        self.options.test || self.options.fixture.is_some()
    }
    pub(super) fn clean_enter(&mut self, cx: &mut Context<Self>) {
        if !self.cleanup.started && !self.cleanup.writing {
            if self.cleanup.memory && self.snapshot.is_none() && !self.clean_demo() {
                return;
            }
            if self.cleanup.memory {
                self.cleanup.allowed = self.prefs.get("cleanupAllowed", HashSet::<String>::new())
            }
            self.clean_scan(cx)
        }
    }
    fn clean_scan(&mut self, cx: &mut Context<Self>) {
        self.scan_scope(false, cx)
    }
    fn scan_scope(&mut self, deep: bool, cx: &mut Context<Self>) {
        let demo = self.clean_demo();
        let closed = !self.cleanup.system && !self.cleanup.memory && self.browsers_idle();
        let s = &mut self.cleanup;
        if s.busy() {
            return;
        }
        s.started = true;
        s.limit = 100;
        s.modal = None;
        let sys = s.system;
        s.message.clear();
        let mem = s.memory;
        let d = *s
            .drive
            .get_or_insert_with(|| if demo { 'C' } else { disk::system() });
        if demo {
            s.selected.clear();
            s.excluded.clear();
            s.data = if sys {
                Scan {
                    info: Some(system_space::example()),
                    ..Default::default()
                }
            } else {
                super::cleanup::demo(mem)
            };
            for e in &s.data.rows {
                if e.kind == Kind::Allowed
                    && let Target::Process(a) = &e.target
                {
                    s.allowed.insert(a.key.clone());
                }
            }
            cx.notify();
            return;
        }
        let snap = mem.then(|| self.snapshot.clone()).flatten();
        let allowed = s.allowed.clone();
        let stop = Arc::new(AtomicBool::new(false));
        s.stop = Some(stop.clone());
        let token = stop.clone();
        let task = cx.background_executor().spawn(async move {
            if sys {
                Scan {
                    info: Some(system_space::scan(&token)),
                    ..Default::default()
                }
            } else if mem {
                memory::scan(
                    snap.as_ref()
                        .map(|x| x.processes.as_slice())
                        .unwrap_or_default(),
                    &allowed,
                )
            } else {
                disk::scan(d, &token, deep, closed)
            }
        });
        cx.spawn(async move |this, cx| {
            let scan = task.await;
            let _ = this.update(cx, |this, cx| {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                this.cleanup.stop = None;
                this.cleanup.selected.clear();
                this.cleanup.excluded.clear();
                this.cleanup.folded = [false; 4];
                this.cleanup.data = scan;
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }
    pub(super) fn clean_key(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        if self.cleanup.modal.is_some() {
            if key == "escape" {
                self.cleanup.modal = None;
                cx.notify()
            }
            return true;
        }
        if key == "f5" {
            self.clean_action(2, cx);
            return true;
        }
        false
    }
    pub(super) fn clean_action(&mut self, n: u8, cx: &mut Context<Self>) {
        if self.nav.page != Page::Cleanup || self.cleanup.writing || self.cleanup.modal.is_some() {
            return;
        }
        let s = &mut self.cleanup;
        match n {
            0 | 1 | 10 => {
                if s.memory == (n == 1) && s.system == (n == 10) {
                    return;
                }
                s.leave();
                s.memory = n == 1;
                s.system = n == 10;
                self.clean_enter(cx)
            }
            2 => {
                if let Some(stop) = s.stop.take() {
                    stop.store(true, Ordering::Relaxed);
                    s.message = tr("cancelled")
                } else {
                    self.scan_scope(true, cx)
                }
            }
            3 => s.modal = Some(Dialog::Help),
            4 if !s.busy() && !s.system && !s.memory => s.modal = Some(Dialog::Drives),
            5 if !s.busy() => {
                let ids = s.quick();
                self.clean_run(&ids, true, false, cx)
            }
            6 if !s.busy() && !s.selected.is_empty() => {
                let mut ids = s.selected.iter().copied().collect::<Vec<_>>();
                ids.sort_unstable();
                s.modal = Some(if s.separate(&ids) {
                    Dialog::Separate
                } else {
                    Dialog::Confirm(ids, false, 0)
                })
            }
            7 => s.selected.clear(),
            8 => s.sort = Some(!s.sort.unwrap_or(false)),
            9 => s.limit += 100,
            11 if s.system => s.modal = Some(Dialog::Comparison),
            12 if s.outcome.is_some() => s.modal = Some(Dialog::Outcome(0)),
            13 => s.modal = Some(Dialog::Coverage),
            14 => s.modal = Some(Dialog::Filter),
            _ => return,
        }
        cx.notify()
    }

    fn clean_run(&mut self, ids: &[usize], quick: bool, force: bool, cx: &mut Context<Self>) {
        let demo = self.clean_demo();
        let closed = quick && !self.cleanup.memory && self.browsers_idle();
        let s = &mut self.cleanup;
        if s.system
            || s.busy()
            || ids.is_empty()
            || quick && force
            || s.separate(ids)
            || quick && ids != s.quick()
        {
            return;
        }
        if !quick
            && !matches!(&s.modal,Some(Dialog::Confirm(expected,f,_)) if *f==force&&expected==ids)
        {
            return;
        }
        let items: Vec<_> = ids
            .iter()
            .filter_map(|i| s.data.rows.get(*i))
            .filter(|e| e.kind.group() == if quick { 0 } else { 1 })
            .cloned()
            .collect();
        if items.len() != ids.len() || force && (!s.memory || ids.len() != 1) {
            return;
        }
        s.modal = None;
        if !quick {
            for id in ids {
                s.selected.remove(id);
            }
        }
        if demo {
            s.message = tr("preview");
            cx.notify();
            return;
        }
        let mem = s.memory;
        let d = s.drive.unwrap_or('C');
        s.writing = true;
        let allowed = s.allowed.clone();
        let count = items.len();
        let task = cx.background_executor().spawn(async move {
            let space = || if mem { memory::space() } else { disk::space(d) };
            let before = space();
            let (done, reasons) = if mem {
                (memory::execute(&items, quick, force, &allowed), Vec::new())
            } else {
                // A dedicated STA keeps shell file operations off the render and COM worker threads.
                std::thread::spawn(move || disk::execute(&items, quick, closed))
                    .join()
                    .unwrap_or_default()
            };
            let after = space();
            (done, reasons, after, before)
        });
        let selected = ids.to_vec();
        cx.spawn(async move |this, cx| {
            let (done, reasons, space, before) = task.await;
            let _ = this.update(cx, |this, cx| {
                let on_page = this.nav.page == Page::Cleanup;
                let s = &mut this.cleanup;
                s.writing = false;
                if on_page && s.started {
                    s.data.space = space;
                    let removed: HashSet<_> = done.iter().map(|i| selected[*i]).collect();
                    let done = removed.len();
                    let gain = outcome::net(before, space);
                    if !mem {
                        s.outcome = Some(outcome::Report::new(
                            &s.data.rows,
                            &selected,
                            &removed,
                            &reasons,
                            before,
                            space,
                        ));
                        s.modal = Some(Dialog::Outcome(0));
                    }
                    s.remove_completed(&removed);
                    s.message = format!(
                        "{} {}  ·  {} {}  ·  {} {}  ·  {}",
                        tr("done"),
                        done,
                        tr("skipped"),
                        count - done,
                        tr("net"),
                        gain,
                        tr("rescan")
                    );
                    if mem {
                        this.host
                            .app()
                            .sampler
                            .send(crate::sampler::Control::Refresh);
                    }
                } else if on_page {
                    this.clean_enter(cx)
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }
    pub(super) fn clean_tools(&self, cx: &Context<Self>) -> Div {
        let m = self.cleanup.memory;
        let btn = |id: &'static str, glyph: &'static str, n, k: &str| {
            let title = tr(k);
            self.tool_button(id, "", Some(glyph), FrontendAction::Clean(n), false, cx)
                .accessibility_label(title.clone())
                .tooltip(move |w, cx| widgets::tooltip(title.clone(), w, cx))
        };
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.segments(
                "cleanup-tabs",
                vec![
                    (
                        tr("disk"),
                        None,
                        FrontendAction::Clean(0),
                        !m && !self.cleanup.system,
                    ),
                    (tr("memory"), None, FrontendAction::Clean(1), m),
                    (
                        tr("systemSpace"),
                        None,
                        FrontendAction::Clean(10),
                        self.cleanup.system,
                    ),
                ],
                cx,
            ))
            .child(if self.cleanup.stop.is_some() {
                btn("clean-stop", "CloseIcon", 2, "cancel")
            } else {
                btn("clean-refresh", "RefreshIcon", 2, "scan")
            })
            .child(btn("clean-help", "InfoIcon", 3, "help"))
    }
    pub(super) fn clean_view(&self, cx: &Context<Self>) -> AnyElement {
        let s = &self.cleanup;
        if s.system {
            return self.space_view(cx);
        }
        let p = self.nav.palette;
        let m = s.memory;
        let (cap, free) = s.data.space;
        let used = cap.saturating_sub(free);
        let amount = |ids: &[usize]| ids.iter().map(|&i| s.data.rows[i].size).sum::<u64>();
        let quick = s.quick();
        let can = amount(&quick);
        let manual = s
            .data
            .rows
            .iter()
            .filter(|e| e.kind.group() == 1)
            .map(|e| e.size)
            .sum::<u64>();
        let pad = || {
            div()
                .rounded(px(8.))
                .bg(p.layer)
                .border_1()
                .border_color(p.stroke)
        };
        let drive = s.drive.unwrap_or('C');
        let title = if m {
            tr("physical")
        } else {
            format!(
                "{drive}:  {}  ▾",
                if drive == disk::system() {
                    tr("os")
                } else {
                    tr("volume")
                }
            )
        };
        let mut heading = div().flex().items_center().justify_between();
        if m {
            heading = heading.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(theme::font(17.))
                    .child(title),
            )
        } else {
            heading = heading.child(
                self.btn("clean-drive", title, None, Plain)
                    .inert_dimmed(s.busy())
                    .on_click(cx.listener(|this, _, _, cx| this.clean_action(4, cx))),
            )
        }
        let ratio = |size: u64| {
            if cap == 0 {
                0.
            } else {
                (size as f32 / cap as f32).clamp(0., 1.)
            }
        };
        heading = heading.child(div().text_color(p.muted).child(if cap > 0 {
            format!(
                "{} {} / {}   {:.0}%",
                tr("used"),
                bytes(used),
                bytes(cap),
                ratio(used) * 100.
            )
        } else {
            "—".into()
        }));
        let other = used
            .saturating_sub(can)
            .saturating_sub(if m { 0 } else { manual });
        let bar = div()
            .h(px(8.))
            .w_full()
            .rounded_full()
            .overflow_hidden()
            .bg(p.stroke_strong)
            .flex()
            .child(div().w(relative(ratio(other))).bg(p.accent))
            .child(div().w(relative(ratio(can))).bg(p.accent.opacity(0.6)))
            .when(!m, |d| {
                d.child(div().w(relative(ratio(manual))).bg(p.muted))
            });
        let legend = format!(
            "{} {}   ·   {} {}   ·   {} {}",
            tr(if m { "allowed" } else { "recommend" }),
            bytes(can),
            tr("manual"),
            bytes(manual),
            tr("available"),
            bytes(free)
        );
        let action = if m {
            tr("quickMem")
        } else {
            format!("{}  {}", tr("quickDisk"), bytes(can))
        };
        let summary = pad()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .py_3()
            .flex_shrink_0()
            .child(icon(if m { "PulseIcon" } else { "DiskIcon" }, p.accent).size(px(36.)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(heading)
                    .child(bar)
                    .child(div().truncate().text_color(p.muted).child(legend)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .items_center()
                    .child(
                        self.btn("clean-quick", action, None, Accent)
                            .inert_dimmed(s.busy() || quick.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.clean_action(5, cx))),
                    )
                    .child(
                        div()
                            .text_color(p.muted)
                            .text_size(theme::font(11.))
                            .child(tr(if m { "noForce" } else { "only" })),
                    ),
            );
        let q = self.process.query.trim().to_lowercase();
        let mut groups: [Vec<Vec<usize>>; 4] = Default::default();
        let mut cats = std::collections::BTreeMap::<Kind, Vec<usize>>::new();
        let mut matches = std::collections::BTreeMap::new();
        for (i, r) in s.data.rows.iter().enumerate() {
            if s.filter.is_some_and(|g| r.kind.group() != g) {
                continue;
            }
            if !q.is_empty()
                && !*matches
                    .entry(r.kind)
                    .or_insert_with(|| tr(r.kind.key()).to_lowercase().contains(&q))
                && !r.title.to_lowercase().contains(&q)
                && !matches!(&r.target,Target::Process(a)if a.path.to_lowercase().contains(&q))
            {
                continue;
            }
            if m {
                groups[r.kind.group()].push(vec![i])
            } else {
                cats.entry(r.kind).or_default().push(i)
            }
        }
        for (k, v) in cats {
            groups[k.group()].push(v)
        }
        let cell = |width: f32| div().w(relative(width)).min_w_0().px_2().overflow_hidden();
        let line = || {
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .px_2()
                .border_b_1()
                .border_color(p.stroke)
        };
        let header = line()
            .h(px(38.))
            .text_color(p.muted)
            .child(cell(0.31).child(tr(if m { "process" } else { "item" })))
            .child(cell(0.14).child(tr("handling")))
            .child(cell(0.31).child(tr("reason")))
            .child(
                cell(0.14)
                    .id("clean-sort")
                    .text_right()
                    .cursor_pointer()
                    .child(format!(
                        "{} {}",
                        tr(if m { "ws" } else { "space" }),
                        match s.sort {
                            Some(false) => "↑",
                            Some(true) => "↓",
                            None => "",
                        }
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.clean_action(8, cx))),
            )
            .child(cell(0.10).text_center().child(tr("action")));
        let mut body = div()
            .id("clean-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let mut shown = 0;
        let all = groups
            .iter()
            .zip(s.folded)
            .filter(|(_, closed)| !*closed)
            .map(|(v, _)| v.len())
            .sum::<usize>();
        for (g, list) in groups.iter_mut().enumerate() {
            if list.is_empty() || shown >= s.limit {
                continue;
            }
            if let Some(desc) = s.sort {
                list.sort_by_key(|v| amount(v));
                if desc {
                    list.reverse()
                }
            }
            let num = list.iter().map(|v| amount(v)).sum();
            let name = match g {
                0 if m => "ready",
                0 => "recommend",
                1 => "manual",
                2 => "uncertain",
                _ => "protected",
            };
            body = body.child(
                div()
                    .id(("clean-section", g))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.cleanup.folded[g] = !this.cleanup.folded[g];
                        cx.notify()
                    }))
                    .px_4()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .bg(p.hover)
                    .text_color(p.muted)
                    .child(
                        icon(
                            ["CheckIcon", "ListIcon", "InfoIcon", "ShieldCheckIcon"][g],
                            p.accent,
                        )
                        .size(px(15.)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .text_color(p.ink)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{}   {}", tr(name), list.len())),
                    )
                    .child(if num == 0 { "—".into() } else { bytes(num) })
                    .child(if s.folded[g] { "▸" } else { "▾" }),
            );
            if s.folded[g] {
                continue;
            }
            for v in list.iter() {
                if shown >= s.limit {
                    break;
                }
                shown += 1;
                let i = v[0];
                let r = &s.data.rows[i];
                let n = amount(v);
                let count = v.iter().filter(|x| s.selected.contains(x)).count();
                let title = if m { r.title.clone() } else { tr(r.kind.key()) };
                let sub = if m {
                    match &r.target {
                        Target::Process(a) => a.path.clone(),
                        _ => tr("protect"),
                    }
                } else if v.len() > 1 {
                    format!("{} {}", v.len(), tr("files"))
                } else {
                    r.title.clone()
                };
                let mut mark = div()
                    .w(px(19.))
                    .flex_shrink_0()
                    .when(g >= 2, |d| d.child(icon("LockIcon", p.muted).size(px(13.))));
                if g == 1 {
                    let copy = v.clone();
                    mark = mark.child(
                        div()
                            .id(("clean-check", i))
                            .size(px(16.))
                            .border_1()
                            .border_color(p.muted)
                            .rounded(px(3.))
                            .cursor_pointer()
                            .when(count > 0, |d| {
                                d.bg(p.accent)
                                    .text_color(p.on_accent)
                                    .child(if count == v.len() { "✓" } else { "−" })
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.cleanup.busy() && this.cleanup.modal.is_none() {
                                    this.cleanup.toggle(&copy);
                                    cx.notify()
                                }
                            })),
                    );
                }
                let action = tr(if g >= 2 {
                    "why"
                } else if m {
                    "manage"
                } else {
                    "details"
                });
                let copy = v.clone();
                body = body.child(
                    line()
                        .h(px(53.))
                        .when(count > 0, |d| d.bg(p.accent.opacity(0.10)))
                        .hover(move |d| d.bg(p.hover))
                        .child(
                            cell(0.31)
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(mark)
                                .child(
                                    icon(
                                        match r.kind {
                                            Kind::Downloads => "DownloadIcon",
                                            Kind::Delivery => "RefreshIcon",
                                            Kind::Bin => "TrashIcon",
                                            Kind::Large => "DiskIcon",
                                            Kind::System | Kind::Protected => "ShieldIcon",
                                            Kind::Swap => "LockIcon",
                                            Kind::Allowed | Kind::App => "AppsIcon",
                                            _ => "FolderIcon",
                                        },
                                        p.muted,
                                    )
                                    .size(px(18.)),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .child(div().truncate().child(title))
                                        .child(
                                            div()
                                                .text_size(theme::font(11.))
                                                .text_color(p.muted)
                                                .truncate()
                                                .child(sub),
                                        ),
                                ),
                        )
                        .child(cell(0.14).truncate().child(tr(match g {
                            0 if m => "allowed",
                            0 if v.iter().all(|x| s.excluded.contains(x)) => "excluded",
                            0 if v.iter().any(|x| s.excluded.contains(x)) => "partialSelect",
                            0 => "quickDisk",
                            1 => "manual",
                            2 => "uncertain",
                            _ => "protect",
                        })))
                        .child(
                            cell(0.31)
                                .text_color(p.muted)
                                .text_size(theme::font(12.))
                                .child(tr(&format!("{}Hint", r.kind.key()))),
                        )
                        .child(cell(0.14).text_right().child(if n == 0 {
                            "—".into()
                        } else {
                            bytes(n)
                        }))
                        .child(
                            cell(0.10).flex().justify_center().child(
                                self.btn_small(format!("clean-info-{i}"), action, None, Plain)
                                    .inert_dimmed(s.busy())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.cleanup.modal = Some(Dialog::Details(copy.clone(), 0));
                                        cx.notify()
                                    })),
                            ),
                        ),
                );
            }
        }
        if all > shown {
            body = body.child(
                self.btn("clean-more", tr("more"), None, Plain)
                    .on_click(cx.listener(|this, _, _, cx| this.clean_action(9, cx))),
            )
        }
        if all == 0 {
            body = body.child(div().p_5().text_color(p.muted).child(tr(if s.busy() {
                "busy"
            } else {
                "empty"
            })))
        }
        let selected = s.selected.iter().copied().collect::<Vec<_>>();
        let hint = if s.busy() {
            tr(if s.writing { "working" } else { "busy" })
        } else if !selected.is_empty() {
            format!(
                "{} {}  ·  {}",
                tr("selected"),
                selected.len(),
                bytes(amount(&selected))
            )
        } else if !s.message.is_empty() {
            s.message.clone()
        } else if self.clean_demo() {
            tr("preview")
        } else if !m {
            tr("scopeHint")
        } else {
            tr(if m { "memHint" } else { "diskHint" })
        };
        let bottom = div()
            .flex()
            .items_center()
            .gap_2()
            .border_t_1()
            .border_color(p.stroke)
            .px_3()
            .py_2()
            .text_color(p.muted)
            .when(!m, |d| {
                d.child(
                    self.btn_small(
                        "clean-filter",
                        tr(
                            ["recommend", "manual", "uncertain", "protected", "allItems"]
                                [s.filter.unwrap_or(4)],
                        ),
                        None,
                        Plain,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.clean_action(14, cx))),
                )
            })
            .child(div().flex_1().min_w_0().truncate().child(hint))
            .when(!m && s.data.skipped > 0, |d| {
                d.child(
                    self.btn_small(
                        "clean-coverage",
                        format!("{} {}", tr("skipped"), s.data.skipped),
                        None,
                        Plain,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.clean_action(13, cx))),
                )
            })
            .when(s.outcome.is_some(), |d| {
                d.child(
                    self.btn_small("clean-result", tr("result"), None, Plain)
                        .on_click(cx.listener(|this, _, _, cx| this.clean_action(12, cx))),
                )
            })
            .when(!selected.is_empty(), |d| {
                d.child(
                    self.btn_small("clean-clear", tr("clear"), None, Plain)
                        .on_click(cx.listener(|this, _, _, cx| this.clean_action(7, cx))),
                )
            })
            .child(
                self.clean_anchor(
                    "cleanup-confirm",
                    self.btn(
                        "clean-selected",
                        tr(if m { "closeSelected" } else { "cleanSelected" }),
                        None,
                        Plain,
                    )
                    .inert_dimmed(s.busy() || selected.is_empty())
                    .on_click(cx.listener(|this, _, _, cx| this.clean_action(6, cx))),
                ),
            );
        div()
            .flex_1()
            .min_h_0()
            .mx(px(12.))
            .flex()
            .flex_col()
            .gap_2()
            .text_color(p.ink)
            .text_size(theme::font(13.))
            .child(summary)
            .child(
                pad()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(header)
                    .child(body)
                    .child(bottom),
            )
            .into_any_element()
    }

    fn clean_dialog(&mut self, next: Option<Dialog>, cx: &mut Context<Self>) {
        self.cleanup.modal = next;
        cx.notify()
    }
    fn clean_permit(&mut self, i: usize, allow: bool, cx: &mut Context<Self>) {
        if self.cleanup.busy() || !self.cleanup.memory {
            return;
        }
        if allow && !matches!(self.cleanup.modal,Some(Dialog::Consent(id))if id==i) {
            return;
        }
        let Some(Target::Process(a)) = self.cleanup.data.rows.get(i).map(|r| &r.target) else {
            return;
        };
        if allow {
            self.cleanup.allowed.insert(a.key.clone());
        } else {
            self.cleanup.allowed.remove(&a.key);
        }
        if !self.clean_demo() {
            self.prefs
                .set("cleanupAllowed", self.cleanup.allowed.clone());
        }
        self.clean_scan(cx);
    }
    pub(super) fn clean_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let s = &self.cleanup;
        let dlg = s.modal.as_ref()?;
        let p = self.nav.palette;
        let mut body = div().flex().flex_col().gap_2();
        let mut actions = div()
            .flex()
            .items_center()
            .justify_end()
            .flex_wrap()
            .gap_2();
        let title = match dlg {
            Dialog::SpaceDetail(i) => {
                let (key, desc, value) = s.data.info.as_ref()?.rows.get(*i)?;
                body = body.child(desc.clone()).child(value.clone()).child(tr(
                    if key == &tr("hibernate") || key == &tr("battery") {
                        "powerHint"
                    } else if key == &tr("dumps") {
                        "dumpHint"
                    } else {
                        "compareHint"
                    },
                ));
                key.clone()
            }
            Dialog::Comparison => {
                if let Some(info) = &s.data.info {
                    for row in &info.comparison {
                        body = body.child(div().py_2().child(row.clone()))
                    }
                }
                body = body.child(tr("compareHint")).child(tr("powerHint"));
                tr("compare")
            }
            Dialog::Outcome(page) => {
                let report = s.outcome.as_ref()?;
                body = body.child(report.content(*page));
                let page = *page;
                let pages = report.pages();
                if pages > 1 {
                    actions = actions.child(format!("{} / {pages}", page + 1));
                    for (key, num) in [
                        ("prev", page.checked_sub(1)),
                        ("next", (page + 1 < pages).then_some(page + 1)),
                    ] {
                        if let Some(num) = num {
                            actions = actions.child(self.btn(key, tr(key), None, Plain).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.clean_dialog(Some(Dialog::Outcome(num)), cx)
                                }),
                            ))
                        }
                    }
                }
                tr("result")
            }
            Dialog::Coverage => {
                body = body.child(tr("coverageHint"));
                format!("{} {}", tr("skipped"), s.data.skipped)
            }
            Dialog::Filter => {
                for (n, k) in ["recommend", "manual", "uncertain", "protected", "allItems"]
                    .into_iter()
                    .enumerate()
                {
                    let group = (n != 4).then_some(n);
                    body = body.child(
                        self.btn(
                            format!("clean-filter-{n}"),
                            tr(k),
                            None,
                            if group == s.filter { Accent } else { Plain },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.cleanup.filter = group;
                            this.cleanup.folded = [false; 4];
                            this.clean_dialog(None, cx)
                        })),
                    )
                }
                tr("handling")
            }
            Dialog::Separate => {
                body = body.child(tr("separateHint"));
                for (key, kind) in [
                    ("bin", Some(Kind::Bin)),
                    ("backup", Some(Kind::Backup)),
                    ("manual", None),
                ] {
                    let mut ids = s
                        .selected
                        .iter()
                        .copied()
                        .filter(|&i| {
                            let k = s.data.rows[i].kind;
                            kind.map_or(!matches!(k, Kind::Bin | Kind::Backup), |x| x == k)
                        })
                        .collect::<Vec<_>>();
                    if !ids.is_empty() {
                        ids.sort_unstable();
                        body = body.child(
                            self.btn(
                                format!("clean-only-{key}"),
                                format!("{} · {}", tr(key), ids.len()),
                                None,
                                Plain,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    this.clean_dialog(
                                        Some(Dialog::Confirm(ids.clone(), false, 0)),
                                        cx,
                                    )
                                },
                            )),
                        )
                    }
                }
                tr("confirm")
            }
            Dialog::Help => {
                if s.memory && !s.allowed.is_empty() {
                    actions = actions.child(
                        self.btn("clean-revoke-all", tr("revokeAll"), None, Plain)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cleanup.allowed.clear();
                                if !this.clean_demo() {
                                    this.prefs.set("cleanupAllowed", Vec::<String>::new());
                                }
                                this.clean_scan(cx);
                            })),
                    );
                }
                body = body.child(tr(if s.system {
                    "compareHint"
                } else if s.memory {
                    "memoryHelp"
                } else {
                    "diskHelp"
                }));
                if !s.memory && !s.system {
                    body = body.child(tr("scopeHint"))
                }
                tr("help")
            }
            Dialog::Drives => {
                for &d in &s.data.drives {
                    let name = format!(
                        "{d}:   {}",
                        tr(if d == disk::system() { "os" } else { "volume" })
                    );
                    body = body.child(
                        self.btn(
                            format!("clean-vol-{d}"),
                            name,
                            None,
                            if s.drive == Some(d) { Accent } else { Plain },
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.cleanup.leave();
                            this.cleanup.drive = Some(d);
                            this.clean_enter(cx);
                        })),
                    );
                }
                tr("volume")
            }
            Dialog::Consent(i) => {
                let i = *i;
                let row = s.data.rows.get(i)?;
                let Target::Process(a) = &row.target else {
                    return None;
                };
                body = body
                    .child(row.title.clone())
                    .child(div().text_color(p.muted).child(a.path.clone()))
                    .child(tr("consent"));
                actions = actions.child(
                    self.btn("clean-permit", tr("allow"), None, Accent)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.clean_permit(i, true, cx)),
                        ),
                );
                tr("allow")
            }
            Dialog::Confirm(ids, force, page) => {
                let force = *force;
                let bin = ids.iter().any(|i| s.data.rows[*i].kind == Kind::Bin);
                let files = ids.iter().any(|i| s.data.rows[*i].kind != Kind::Bin);
                if files {
                    body = body.child(tr(if force {
                        "forceWarn"
                    } else if s.memory {
                        "closeWarn"
                    } else {
                        "fileWarn"
                    }))
                }
                if bin {
                    body = body.child(div().font_weight(FontWeight::SEMIBOLD).child(tr("binWarn")))
                }
                if !s.memory {
                    let size = ids.iter().map(|&i| s.data.rows[i].size).sum::<u64>();
                    body = body.child(format!(
                        "{} {}   ·   {} {}",
                        tr("space"),
                        bytes(size),
                        tr("estimate"),
                        if bin { bytes(size) } else { bytes(0) }
                    ));
                    if ids.iter().any(|&i| s.data.rows[i].kind == Kind::Backup) {
                        body = body.child(tr("backupHint"))
                    }
                }
                let page = *page;
                let mut list = div()
                    .id(("clean-confirm-list", page))
                    .max_h(px(220.))
                    .overflow_y_scroll();
                for &i in ids.iter().skip(100 * page).take(100) {
                    let e = &s.data.rows[i];
                    list = list.child(div().py_1().child(format!(
                        "{}   ·   {}   ·   {}",
                        tr(e.kind.key()),
                        e.title,
                        bytes(e.size)
                    )));
                }
                body = body.child(list);
                let pages = ids.len().div_ceil(100);
                if pages > 1 {
                    let mut controls = div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(format!("{} / {pages}", page + 1));
                    for (key, n) in [
                        ("prev", page.checked_sub(1)),
                        ("next", (page + 1 < pages).then_some(page + 1)),
                    ] {
                        if let Some(n) = n {
                            controls = controls.child(
                                self.btn_small(key, tr(key), None, Plain)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if let Some(Dialog::Confirm(_, _, ref mut current)) =
                                            this.cleanup.modal
                                        {
                                            *current = n;
                                            cx.notify()
                                        }
                                    })),
                            )
                        }
                    }
                    body = body.child(controls)
                }
                let selected = ids.clone();
                actions = actions.child(
                    self.btn(
                        "clean-do",
                        tr(if force {
                            "force"
                        } else if s.memory {
                            "closeSelected"
                        } else {
                            "cleanSelected"
                        }),
                        None,
                        Accent,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.clean_run(&selected, false, force, cx)
                    })),
                );
                format!("{}  ·  {}", tr("confirm"), ids.len())
            }
            Dialog::Details(ids, page) => {
                let i = *ids.first()?;
                let r = s.data.rows.get(i)?;
                body = body.child(
                    div()
                        .text_color(p.muted)
                        .child(tr(&format!("{}Hint", r.kind.key()))),
                );
                if r.kind == Kind::Swap {
                    actions = actions.child(
                        self.btn("clean-space", tr("systemSpace"), None, Accent)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.cleanup.modal = None;
                                this.clean_action(10, cx)
                            })),
                    )
                }
                if let Target::Process(a) = &r.target {
                    body = body.child(a.path.clone());
                    if s.allowed.contains(&a.key) {
                        actions = actions.child(
                            self.btn("clean-revoke", tr("revoke"), None, Plain)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.clean_permit(i, false, cx)
                                })),
                        );
                    } else {
                        actions = actions.child(self.clean_anchor(
                            "cleanup-consent",
                            self.btn("clean-allow", tr("allow"), None, Plain).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.clean_dialog(Some(Dialog::Consent(i)), cx)
                                }),
                            ),
                        ));
                    }
                }
                if r.kind == Kind::App {
                    actions =
                        actions.child(self.clean_anchor(
                            "cleanup-force",
                            self.btn("clean-force", tr("force"), None, Plain).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.clean_dialog(Some(Dialog::Confirm(vec![i], true, 0)), cx)
                                }),
                            ),
                        ));
                    actions = actions.child(
                        self.btn("clean-close-app", tr("closeApp"), None, Accent)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.clean_dialog(Some(Dialog::Confirm(vec![i], false, 0)), cx)
                            })),
                    );
                }
                let mut list = div()
                    .id(("clean-details", *page))
                    .max_h(px(285.))
                    .overflow_y_scroll();
                const PAGE: usize = 40;
                for &idx in ids.iter().skip(*page * PAGE).take(PAGE) {
                    let e = &s.data.rows[idx];
                    let auto = e.kind.group() == 0;
                    let checked = if auto {
                        !s.excluded.contains(&idx)
                    } else {
                        s.selected.contains(&idx)
                    };
                    let mut line = div()
                        .py_2()
                        .border_b_1()
                        .border_color(p.stroke)
                        .flex()
                        .gap_2()
                        .items_center();
                    if e.kind.group() <= 1 && !s.memory {
                        line = line.child(
                            self.btn_small(
                                format!("clean-one-{idx}"),
                                if checked { "✓" } else { "＋" },
                                None,
                                if checked { Accent } else { Plain },
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if auto {
                                        if !this.cleanup.excluded.remove(&idx) {
                                            this.cleanup.excluded.insert(idx);
                                        }
                                    } else {
                                        this.cleanup.toggle(&[idx])
                                    }
                                    cx.notify()
                                },
                            )),
                        );
                    }
                    list = list.child(
                        line.child(div().flex_1().min_w_0().child(match &e.target {
                            Target::Copy(copy) => {
                                format!("{}\n{} · {}", e.title, tr("kept"), copy.keep.display())
                            }
                            Target::File(_, id) if id.bytes != e.size => {
                                format!("{}\n{} · {}", e.title, tr("logical"), bytes(id.bytes))
                            }
                            _ => e.title.clone(),
                        }))
                        .child(div().text_color(p.muted).child(if e.size > 0 {
                            bytes(e.size)
                        } else {
                            "—".into()
                        })),
                    );
                }
                body = body.child(list);
                let pages = ids.len().div_ceil(PAGE);
                if pages > 1 {
                    let page = *page;
                    actions = actions.child(format!("{} / {pages}", page + 1));
                    for (key, num) in [
                        ("prev", page.checked_sub(1)),
                        ("next", (page + 1 < pages).then_some(page + 1)),
                    ] {
                        if let Some(num) = num {
                            let copy = ids.clone();
                            actions = actions.child(self.btn(key, tr(key), None, Plain).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.clean_dialog(Some(Dialog::Details(copy.clone(), num)), cx)
                                }),
                            ));
                        }
                    }
                }
                tr(r.kind.key())
            }
        };
        let cancel = matches!(dlg, Dialog::Consent(_) | Dialog::Confirm(..));
        actions = actions.child(
            self.btn(
                "clean-dismiss",
                tr(if cancel { "cancel" } else { "dismiss" }),
                None,
                Plain,
            )
            .on_click(cx.listener(|this, _, _, cx| this.clean_dialog(None, cx))),
        );
        let content = div()
            .id("clean-dialog")
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .max_w(relative(0.95))
            .w(px(580.))
            .max_h(relative(0.9))
            .overflow_y_scroll()
            .bg(widgets::solid(p.flyout))
            .border_1()
            .border_color(p.stroke_strong)
            .rounded(px(8.))
            .shadow_lg()
            .text_color(p.ink)
            .text_size(theme::font(13.))
            .child(
                div()
                    .text_size(theme::font(19.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(body)
            .child(actions);
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(black().opacity(0.32))
                .flex()
                .items_center()
                .justify_center()
                .child(content)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, AtomicBool, Cleanup, Ordering, demo};
    #[test]
    fn cleanup_releases_large_scan_state_on_leave() {
        let mut view = Cleanup {
            data: demo(false),
            ..Default::default()
        };
        let row = view.data.rows[0].clone();
        view.data.rows.resize(super::disk::LIMIT, row);
        view.excluded.extend(0..super::disk::LIMIT);
        view.selected.insert(0);
        view.allowed.insert(String::from("sample"));
        assert!(view.quick().is_empty());
        view.leave();
        assert_eq!(view.data.rows.capacity(), 0);
        assert_eq!(view.excluded.capacity(), 0);
        assert_eq!(view.selected.capacity(), 0);
        assert_eq!(view.allowed.capacity(), 0);
    }
    #[test]
    fn cleanup_quick_and_manual_scopes_are_disjoint() {
        for memory in [false, true] {
            let mut s = Cleanup {
                memory,
                data: demo(memory),
                ..Default::default()
            };
            let ids = (0..s.data.rows.len()).collect::<Vec<_>>();
            s.toggle(&ids);
            assert_eq!(s.quick(), vec![0, 1]);
            assert_eq!(s.selected.len(), if memory { 3 } else { 4 });
            assert!(s.selected.iter().all(|&i| s.data.rows[i].kind.group() == 1));
            let stop = Arc::new(AtomicBool::new(false));
            s.stop = Some(stop.clone());
            s.leave();
            assert!(
                s.selected.is_empty() && s.data.rows.is_empty() && stop.load(Ordering::Relaxed)
            );
        }
    }
}
