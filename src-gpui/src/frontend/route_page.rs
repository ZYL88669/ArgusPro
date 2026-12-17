//! The route list uses the same toolbar, typography and palette as Connections.
use super::*;
use crate::routes::{self, Card, Change, Route, Snapshot};
use widgets::Tone::{Accent, Plain};

fn notice(k: &str) -> String {
    match k {
        "adapter" => label("shell.routes.adapterError"),
        "invalid" => label("shell.routes.invalid"),
        "duplicate" => label("shell.routes.duplicate"),
        "readError" => label("shell.routes.readError"),
        "writeError" => label("shell.routes.writeError"),
        "stale" => label("shell.routes.stale"),
        "cancelled" => label("shell.routes.cancelled"),
        "ok" => label("shell.routes.verified"),
        "reading" => label("shell.routes.reading"),
        "busy" => label("shell.routes.busy"),
        "test" => label("shell.routes.test"),
        _ => String::new(),
    }
}
#[derive(Default)]
pub(super) struct RoutePage {
    data: Snapshot,
    busy: bool,
    writing: bool,
    request_id: u64,
    loaded: bool,
    status: &'static str,
    grouped: bool,
    hide: bool,
    filter: u8,
    selected: Option<Route>,
    form: Option<Form>,
    confirm: Option<Change>,
    sort: usize,
    desc: bool,
}
struct Form {
    original: Option<Route>,
    fields: Vec<Entity<InputState>>,
    card: usize,
    keep: bool,
    subnet: bool,
    error: &'static str,
    _watch: Vec<Subscription>,
}
impl RoutePage {
    pub(super) fn dialog_open(&self) -> bool {
        self.form.is_some() || self.confirm.is_some()
    }

    fn begin_request(&mut self, writing: bool) {
        self.request_id = self.request_id.wrapping_add(1);
        self.busy = true;
        self.writing = writing;
        // A periodic read keeps the current footer until the result is available.
        if writing {
            self.status = "busy";
        }
    }

    // A confirmed write can supersede an earlier read. Never let its late
    // result replace newer data or reorder the adapters in an open editor.
    fn finish_request(&mut self, id: u64) -> bool {
        if self.request_id != id {
            return false;
        }
        self.busy = false;
        self.writing = false;
        if self.status == "reading" {
            self.status = "";
        }
        !self.dialog_open()
    }

    fn install_snapshot(&mut self, snapshot: Snapshot) {
        self.selected = self
            .selected
            .take()
            .filter(|row| snapshot.rows.contains(row));
        self.data = snapshot;
        self.loaded = true;
    }

    pub(super) fn report(&self) -> serde_json::Value {
        serde_json::json!({
            "selected": self.selected.as_ref().map(|r| &r.dest),
            "editor": self.form.as_ref().map(|f| if f.original.is_some() { "edit" } else { "add" }),
            "delete": self.confirm.as_ref().is_some_and(|c| c.after.is_none()),
            "request": self.request_id,
        })
    }

    pub(super) fn close(&mut self) {
        self.form = None;
        self.confirm = None;
    }
}
impl Form {
    fn value(&self, i: usize, cx: &App) -> String {
        self.fields[i].read(cx).value().trim().to_string()
    }
    fn target(&self, cx: &App) -> Option<(std::net::Ipv4Addr, u8)> {
        let v = self.value(0, cx);
        if v.contains('/') {
            return routes::parse(&v);
        }
        let p = if self.subnet {
            self.value(1, cx)
                .parse::<u8>()
                .ok()
                .filter(|n| (1..32).contains(n))?
        } else {
            32
        };
        Some((v.parse().ok()?, p))
    }
    fn request(&self, s: &Snapshot, cx: &App) -> Result<Change, &'static str> {
        let (a, p) = self.target(cx).ok_or("invalid")?;
        let c = s.cards.get(self.card).ok_or("adapter")?.clone();
        let row = Route {
            dest: format!("{}/{p}", routes::network(a, p)),
            gateway: self.value(2, cx).parse().map_err(|_| "invalid")?,
            index: c.index,
            alias: c.name.clone(),
            metric: self.value(3, cx).parse().map_err(|_| "invalid")?,
            manual: true,
            keep: self.keep,
        };
        let change = Change::new(self.original.clone(), Some(row), Some(c));
        change.check(s)?;
        Ok(change)
    }
}
impl Desktop {
    pub(super) fn route_key(&mut self, key: &str, w: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.split.dialog() {
            if key == "escape" && self.overlay.select.is_none() {
                self.split_cancel(w, cx);
                return true;
            }
            return false;
        }
        if self.routes.dialog_open() {
            if key == "escape" {
                if self.routes.confirm.take().is_none() || self.routes.form.is_none() {
                    self.routes.close();
                    self.nav.focus.focus(w, cx)
                }
                cx.notify();
                return true;
            }
            return self.routes.confirm.is_some();
        }
        if self.process.search.read(cx).focus_handle(cx).is_focused(w) {
            return false;
        }
        match key {
            "insert" => self.route_action(1, w, cx),
            "f5" => self.route_action(0, w, cx),
            "escape" if self.process.query.is_empty() => {
                self.routes.selected = None;
                cx.notify()
            }
            _ => return false,
        }
        true
    }
    pub(super) fn route_refresh(&mut self, cx: &mut Context<Self>) {
        if self.split.tab
            || self.routes.busy
            || self.routes.dialog_open()
            || self.overlay.popup.is_some()
        {
            return;
        }
        if self.options.test || self.options.fixture.is_some() {
            self.routes.begin_request(false);
            self.routes.finish_request(self.routes.request_id);
            self.routes.install_snapshot(example());
            self.routes.status = "test";
            cx.notify();
            return;
        }
        self.route_request(None, cx)
    }
    fn route_request(&mut self, change: Option<Change>, cx: &mut Context<Self>) {
        if self.routes.writing || (self.routes.busy && change.is_none()) {
            return;
        }
        if self.options.test || self.options.fixture.is_some() {
            self.routes.status = "test";
            self.routes.close();
            cx.notify();
            return;
        }
        let memo = self
            .routes
            .form
            .as_ref()
            .map(|f| f.value(4, cx))
            .unwrap_or_default();
        self.routes.begin_request(change.is_some());
        let request_id = self.routes.request_id;
        self.routes.close();
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let result = if let Some(c) = &change {
                if c.before == c.after {
                    Ok(())
                } else {
                    routes::elevate(c)
                }
            } else {
                Ok(())
            };
            (result, routes::read(), change)
        });
        cx.spawn(async move |this, cx| {
            let (result, fresh, change) = task.await;
            let _ = this.update(cx, |this, cx| {
                let ui = &mut this.routes;
                if !ui.finish_request(request_id) {
                    return;
                }
                ui.status = "";
                match fresh {
                    Err(e) => {
                        ui.status = e;
                        ui.selected = None;
                        ui.loaded = false;
                        ui.data = Snapshot::default()
                    }
                    Ok(s) => {
                        ui.install_snapshot(s);
                        if let Err(e) = result {
                            ui.status = e
                        } else if let Some(c) = change {
                            if c.observed(&ui.data) {
                                ui.status = "ok";
                                let mut notes: HashMap<String, String> =
                                    this.prefs.get("routeNotes", HashMap::new());
                                if let Some(old) = c.before {
                                    notes.remove(&old.key());
                                }
                                if let Some(row) = c.after {
                                    if !memo.is_empty() {
                                        notes.insert(row.key(), memo.chars().take(100).collect());
                                    }
                                    ui.selected = Some(row)
                                }
                                this.prefs.set("routeNotes", notes);
                            } else {
                                ui.status = "writeError"
                            }
                        }
                    }
                }
                cx.notify()
            });
        })
        .detach();
    }
    fn route_edit(&mut self, old: Option<Route>, window: &mut Window, cx: &mut Context<Self>) {
        let ui = &mut self.routes;
        if ui.writing
            || !ui.loaded
            || old
                .as_ref()
                .is_some_and(|r| !ui.data.editable(r) || !ui.data.rows.contains(r))
        {
            return;
        }
        let notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
        let mut vals = [
            String::new(),
            "24".into(),
            String::new(),
            "1".into(),
            String::new(),
        ];
        let mut keep = true;
        let mut subnet = false;
        let mut card = 0;
        if let Some(r) = &old {
            let Some((ip, p)) = routes::parse(&r.dest) else {
                return;
            };
            vals[0] = ip.to_string();
            subnet = p < 32;
            if subnet {
                vals[1] = p.to_string()
            }
            vals[2] = r.gateway.to_string();
            vals[3] = r.metric.to_string();
            vals[4] = notes.get(&r.key()).cloned().unwrap_or_default();
            keep = r.keep;
            card = ui
                .data
                .cards
                .iter()
                .position(|c| {
                    c.index == r.index
                        && routes::network(c.ip, c.prefix) == routes::network(r.gateway, c.prefix)
                })
                .unwrap_or(ui.data.cards.len())
        }
        let mut watch = Vec::new();
        let fields = vals
            .into_iter()
            .map(|v| {
                let f = cx.new(|cx| {
                    let mut state = InputState::new(window, cx);
                    state.set_value(v, window, cx);
                    state
                });
                watch.push(cx.subscribe_in(&f, window, |this, _, event, _, cx| {
                    if matches!(event, InputEvent::Change) {
                        if let Some(f) = &mut this.routes.form {
                            f.error = ""
                        }
                        cx.notify()
                    }
                }));
                f
            })
            .collect::<Vec<_>>();
        fields[0].read(cx).focus_handle(cx).focus(window, cx);
        ui.form = Some(Form {
            original: old,
            fields,
            card,
            keep,
            subnet,
            error: "",
            _watch: watch,
        });
        cx.notify()
    }
    pub(super) fn route_action(&mut self, action: u8, w: &mut Window, cx: &mut Context<Self>) {
        if self.nav.page != Page::Routes || self.split.dialog() || self.routes.dialog_open() {
            return;
        }
        if matches!(action, 8 | 9) {
            self.split.tab = action == 9;
            if self.split.tab {
                self.split_init()
            } else {
                self.route_refresh(cx)
            }
            cx.notify();
            return;
        }
        if self.split.tab {
            match action {
                0 => self
                    .host
                    .app()
                    .sampler
                    .send(crate::sampler::Control::Refresh),
                1 => self.split_edit(None, w, cx),
                4 => self.split.grouped = true,
                5 => self.split.grouped = false,
                6 => self.split.hide_disabled = !self.split.hide_disabled,
                _ => return,
            }
            cx.notify();
            return;
        }
        if self.routes.writing {
            return;
        }
        let row = self.routes.selected.clone();
        match action {
            0 => {
                self.routes.status = "reading";
                self.route_refresh(cx);
            }
            1 => self.route_edit(None, w, cx),
            2 | 3 => {
                if let Some(old) = row
                    .filter(|r| self.routes.data.editable(r) && self.routes.data.rows.contains(r))
                {
                    if action == 2 {
                        self.route_edit(Some(old), w, cx)
                    } else {
                        self.routes.confirm = Some(Change::new(Some(old), None, None))
                    }
                } else if self.routes.loaded {
                    self.routes.status = "stale";
                }
            }
            4 => self.routes.grouped = true,
            5 => self.routes.grouped = false,
            6 => self.routes.hide = !self.routes.hide,
            7 => self.routes.filter = (self.routes.filter + 1) % 3,
            _ => {}
        }
        cx.notify()
    }
    fn route_menu(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let mut items = vec![MenuItem::new(
            label("shell.routes.add"),
            FrontendAction::Route(1),
        )];
        if self
            .routes
            .selected
            .as_ref()
            .is_some_and(|r| self.routes.data.editable(r))
        {
            items.push(MenuItem::new(
                label("shell.routes.edit"),
                FrontendAction::Route(2),
            ));
            items.push(MenuItem::new(
                label("shell.routes.remove"),
                FrontendAction::Route(3),
            ));
        }
        items.push(MenuItem::new(
            label("shell.routes.refresh"),
            FrontendAction::Route(0),
        ));
        self.open_popup(items, w, cx);
    }
    pub(super) fn route_controls(&self, cx: &Context<Self>) -> Div {
        let ui = &self.routes;
        let btn = |id: &'static str, glyph: &'static str, act, pressed, title: String| {
            self.tool_button(
                id,
                String::new(),
                Some(glyph),
                FrontendAction::Route(act),
                pressed,
                cx,
            )
            .accessibility_label(title.clone())
            .tooltip(move |w, cx| widgets::tooltip(title.to_owned(), w, cx))
        };
        let tabs = self.segments(
            "route-tabs",
            vec![
                (
                    label("shell.appRouting.routes"),
                    None,
                    FrontendAction::Route(8),
                    !self.split.tab,
                ),
                (
                    label("shell.appRouting.apps"),
                    None,
                    FrontendAction::Route(9),
                    self.split.tab,
                ),
            ],
            cx,
        );
        let toolbar = div().flex().items_center().gap_2().child(tabs);
        let (grouped, hidden, toggle, refresh, add) = if self.split.tab {
            (
                self.split.grouped,
                self.split.hide_disabled,
                label("shell.appRouting.toggleDisabled"),
                label("shell.appRouting.refreshAdapters"),
                label("shell.appRouting.add"),
            )
        } else {
            (
                ui.grouped,
                ui.hide,
                label("shell.routes.toggle"),
                label("shell.routes.refresh"),
                label("shell.routes.add"),
            )
        };
        let group = vec![
            (
                String::new(),
                Some("AppsIcon"),
                FrontendAction::Route(4),
                grouped,
            ),
            (
                String::new(),
                Some("ListIcon"),
                FrontendAction::Route(5),
                !grouped,
            ),
        ];
        toolbar
            .child(self.segments("routes-mode", group, cx))
            .child(btn(
                "routes-hide",
                if hidden { "EyeOffIcon" } else { "EyeIcon" },
                6,
                hidden,
                toggle,
            ))
            .child(btn("routes-refresh", "RefreshIcon", 0, false, refresh))
            .child(btn("routes-add", "PlusIcon", 1, false, add))
    }
    pub(super) fn route_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.split.tab {
            return self.split_view(window, cx);
        }
        let p = self.nav.palette;
        let ui = &self.routes;
        let notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
        let q = self.process.query.trim().to_lowercase();
        let mut rows = ui
            .data
            .rows
            .iter()
            .filter(|r| {
                let protected = !ui.data.editable(r);
                (!ui.hide || !(r.special() || ui.data.broadcast(r)))
                    && match ui.filter {
                        1 => !protected,
                        2 => protected,
                        _ => true,
                    }
                    && (q.is_empty()
                        || r.description().to_lowercase().contains(&q)
                        || notes
                            .get(&r.key())
                            .is_some_and(|n| n.to_lowercase().contains(&q)))
            })
            .collect::<Vec<_>>();
        rows.sort_by(|a, b| {
            let by = match ui.sort {
                1 => routes::parse(&a.dest)
                    .map(|v| v.1)
                    .cmp(&routes::parse(&b.dest).map(|v| v.1)),
                2 => a.gateway.cmp(&b.gateway),
                3 => a.alias.cmp(&b.alias),
                4 => a.metric.cmp(&b.metric),
                5 => notes.get(&a.key()).cmp(&notes.get(&b.key())),
                _ => routes::parse(&a.dest).cmp(&routes::parse(&b.dest)),
            };
            let by = if ui.desc { by.reverse() } else { by };
            if ui.grouped {
                a.index.cmp(&b.index).then(by)
            } else {
                by
            }
        });
        let titles = [
            label("shell.routes.destination"),
            label("shell.routes.mask"),
            label("shell.routes.nextHop"),
            label("shell.routes.adapter"),
            label("shell.routes.metric"),
            label("shell.routes.notes"),
            match ui.filter {
                1 => label("shell.routes.customFilter"),
                2 => label("shell.routes.systemFilter"),
                _ => label("shell.routes.typeFilter"),
            },
        ];
        let width = f32::from(window.viewport_size().width);
        let compact = width < 840.;
        let widths = if compact {
            [0.305, 0., 0.238, 0.172, 0.119, 0., 0.166]
        } else if width < 995. {
            [0.245, 0.198, 0.185, 0.145, 0.091, 0., 0.136]
        } else {
            [0.20, 0.168, 0.16, 0.13, 0.08, 0.142, 0.12]
        };
        let cell = |i: usize| {
            div()
                .w(relative(widths[i]))
                .flex_shrink_0()
                .overflow_hidden()
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .when(i == 4, |d| d.justify_end())
        };
        let mut head = div()
            .flex()
            .items_center()
            .h(px(38.))
            .flex_shrink_0()
            .text_size(theme::font(12.))
            .text_color(p.muted)
            .border_b_1()
            .border_color(p.stroke);
        for (i, title) in titles.into_iter().enumerate() {
            if widths[i] == 0. {
                continue;
            }
            head = head.child(
                cell(i)
                    .id(("route-sort", i))
                    .h_full()
                    .hover(move |s| s.bg(p.hover))
                    .child(title)
                    .when(ui.sort == i, |d| {
                        d.child(
                            icon(if ui.desc { "ChevronDown" } else { "ChevronUp" }, p.muted)
                                .size(px(12.)),
                        )
                    })
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if i == 6 {
                            this.route_action(7, w, cx)
                        } else {
                            this.routes.desc = this.routes.sort == i && !this.routes.desc;
                            this.routes.sort = i;
                            cx.notify()
                        }
                    })),
            );
        }
        let total = rows.len();
        let custom = rows.iter().filter(|r| ui.data.editable(r)).count();
        let mut body = div()
            .id("route-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pt_1();
        let mut group = None;
        for (n, &r) in rows.iter().enumerate() {
            if ui.grouped && group != Some(r.index) {
                group = Some(r.index);
                body = body.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_color(p.muted)
                        .child(format!("{}  ·  #{}", r.alias, r.index)),
                );
            }
            let manual = ui.data.editable(r);
            let (typ, color) = if r.dest == "0.0.0.0/0" {
                (label("shell.routes.default"), p.accent)
            } else if r.special() || ui.data.broadcast(r) {
                (
                    if r.dest.starts_with("224.") {
                        label("shell.routes.multicast")
                    } else {
                        label("shell.routes.broadcast")
                    },
                    p.faint,
                )
            } else if manual {
                (
                    if r.keep {
                        label("shell.routes.persistent")
                    } else {
                        label("shell.routes.temporary")
                    },
                    p.group_users[1],
                )
            } else if r.gateway.is_unspecified() {
                (
                    if r.dest.ends_with("/32") {
                        label("shell.routes.local")
                    } else {
                        label("shell.routes.connected")
                    },
                    p.muted,
                )
            } else {
                (label("shell.routes.system"), p.muted)
            };
            let gw = if r.gateway.is_unspecified() {
                label("shell.routes.onLink").to_string()
            } else {
                r.gateway.to_string()
            };
            let mask = routes::parse(&r.dest)
                .map(|(_, p)| routes::mask(p).to_string())
                .unwrap_or_default();
            let (left, right) = (r.clone(), r.clone());
            let mut line = div()
                .id(("route-row", n))
                .flex()
                .items_center()
                .h(px(30.))
                .rounded(px(4.))
                .text_size(theme::font(if compact { 12. } else { 13. }))
                .when(ui.selected.as_ref() == Some(r), |d| {
                    d.bg(p.accent.opacity(0.15))
                })
                .hover(move |d| d.bg(p.hover))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, w, cx| {
                        this.routes.selected = Some(left.clone());
                        if e.click_count >= 2 && manual {
                            this.route_edit(Some(left.clone()), w, cx)
                        }
                        cx.notify()
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _, w, cx| {
                        this.routes.selected = Some(right.clone());
                        this.route_menu(w, cx);
                        cx.notify()
                    }),
                );
            for (i, val) in [
                r.dest.clone(),
                mask,
                gw,
                r.alias.clone(),
                r.metric.to_string(),
                notes.get(&r.key()).cloned().unwrap_or_default(),
                typ,
            ]
            .into_iter()
            .enumerate()
            {
                if widths[i] == 0. {
                    continue;
                }
                line = line.child(
                    cell(i)
                        .when(i == 0, |d| {
                            d.child(
                                icon(
                                    if r.dest == "0.0.0.0/0" {
                                        "GlobeIcon"
                                    } else {
                                        "NetworkIcon"
                                    },
                                    p.muted,
                                )
                                .size(px(15.)),
                            )
                        })
                        .when(i == 6, |d| {
                            d.child(div().size(px(7.)).rounded_full().bg(color))
                        })
                        .when(
                            matches!(i, 0 | 1 | 4) || (i == 2 && !r.gateway.is_unspecified()),
                            |d| d.font_family(theme::mono_font()),
                        )
                        .when(matches!(i, 1 | 5), |d| d.text_color(p.muted))
                        .child(div().truncate().child(val)),
                );
            }
            body = body.child(line);
        }
        if total == 0 {
            body = body.child(div().p_4().text_color(p.muted).child(
                if !ui.loaded && ui.busy && ui.status.is_empty() {
                    label("shell.routes.reading")
                } else if !ui.loaded {
                    notice("readError")
                } else {
                    label("shell.routes.empty")
                },
            ))
        }
        let hint = if !ui.status.is_empty() {
            notice(ui.status)
        } else {
            label("shell.routes.hint")
        };
        let footer = div()
            .flex()
            .flex_shrink_0()
            .justify_between()
            .px_3()
            .py_1p5()
            .border_t_1()
            .border_color(p.stroke)
            .text_size(theme::font(12.))
            .text_color(p.muted)
            .child(format!(
                "{} {total}  ·  {} {custom}",
                label("shell.routes.routes"),
                label("shell.routes.custom")
            ))
            .child(div().truncate().child(hint));
        div()
            .mx(px(12.))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .border_1()
            .border_color(p.stroke)
            .rounded(px(8.))
            .overflow_hidden()
            .bg(p.layer)
            .child(
                div()
                    .id("routes-horizontal")
                    .flex_1()
                    .min_h_0()
                    .overflow_x_scroll()
                    .child(
                        div()
                            .min_w(px(if compact {
                                620.
                            } else if width < 995. {
                                806.
                            } else {
                                958.
                            }))
                            .size_full()
                            .px_1()
                            .flex()
                            .flex_col()
                            .child(head)
                            .child(body),
                    ),
            )
            .child(footer)
            .into_any_element()
    }
    pub(super) fn route_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let ui = &self.routes;
        if self.nav.page != Page::Routes || (ui.form.is_none() && ui.confirm.is_none()) {
            return None;
        }
        let p = self.nav.palette;
        let mut box_ = div()
            .id("route-editor")
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .max_w(relative(0.95))
            .w(px(452.))
            .max_h(relative(0.94))
            .overflow_y_scroll()
            .bg(widgets::solid(p.flyout))
            .border_1()
            .border_color(p.stroke_strong)
            .rounded(px(8.))
            .shadow_lg()
            .text_color(p.ink)
            .text_size(theme::font(13.));
        let title = |t: String| {
            div()
                .text_size(theme::font(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(t)
        };
        let btn = |id: &'static str, t: String, tone| self.btn(id, t, None, tone).flex_1();
        let cancel = btn("route-cancel", label("shell.routes.cancel"), Plain).on_click(
            cx.listener(|this, _, w, cx| {
                if this.routes.confirm.take().is_none() || this.routes.form.is_none() {
                    this.routes.close();
                    this.nav.focus.focus(w, cx)
                }
                cx.notify()
            }),
        );
        if let Some(change) = &ui.confirm {
            let deleting = change.after.is_none();
            let editing = change.before.is_some();
            box_ = box_.child(title(if deleting {
                label("shell.routes.confirmDelete")
            } else if editing {
                label("shell.routes.confirmEdit")
            } else {
                label("shell.routes.confirmAdd")
            }));
            for (caption, r) in [
                (label("shell.routes.current"), &change.before),
                (label("shell.routes.changed"), &change.after),
            ] {
                if let Some(r) = r {
                    box_ = box_
                        .child(div().text_color(p.muted).child(format!(
                            "{}  ·  {} {}  ·  {}",
                            caption,
                            label("shell.routes.metric"),
                            r.metric,
                            if r.keep {
                                label("shell.routes.permanent")
                            } else {
                                label("shell.routes.temporary")
                            }
                        )))
                        .child(r.description())
                }
            }
            if change
                .after
                .as_ref()
                .is_some_and(|r| ui.data.overlaps(r, change.before.as_ref()))
            {
                box_ = box_.child(
                    div()
                        .text_color(p.danger)
                        .child(label("shell.routes.overlap")),
                )
            }
            box_ = box_
                .child(div().text_color(p.muted).child(label("shell.routes.risk")))
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            btn(
                                "route-apply",
                                if deleting {
                                    label("shell.routes.delete")
                                } else {
                                    label("shell.routes.apply")
                                },
                                Accent,
                            )
                            .on_click(cx.listener(|this, _, w, cx| {
                                if let Some(c) = this.routes.confirm.take() {
                                    if c.check(&this.routes.data).is_ok() {
                                        this.route_request(Some(c), cx)
                                    } else {
                                        this.routes.status = "stale";
                                        this.routes.close()
                                    }
                                    this.nav.focus.focus(w, cx);
                                    cx.notify()
                                }
                            })),
                        )
                        .child(cancel),
                );
        } else if let Some(f) = &ui.form {
            let field = |i: usize, t: String| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .child(t)
                    .child(widgets::input(&f.fields[i]))
            };
            box_ = box_.child(title(if f.original.is_some() {
                label("shell.routes.edit")
            } else {
                label("shell.routes.add")
            }));
            let mut mode = div().flex().gap_1();
            for (flag, id, t) in [
                (false, "route-one", label("shell.routes.single")),
                (true, "route-subnet", label("shell.routes.subnet")),
            ] {
                mode = mode.child(
                    self.tool_face(id, t, None, flag == f.subnet)
                        .flex_1()
                        .on_click(cx.listener(move |this, _, w, cx| {
                            if let Some(f) = &mut this.routes.form {
                                if let Some((ip, p)) = f.target(cx) {
                                    f.fields[0]
                                        .update(cx, |s, cx| s.set_value(ip.to_string(), w, cx));
                                    if p < 32 {
                                        f.fields[1]
                                            .update(cx, |s, cx| s.set_value(p.to_string(), w, cx))
                                    }
                                }
                                f.subnet = flag;
                                f.error = "";
                                cx.notify()
                            }
                        })),
                )
            }
            box_ = box_.child(mode).child(
                div()
                    .flex()
                    .gap_3()
                    .child(field(0, label("shell.routes.target")))
                    .when(f.subnet, |d| {
                        d.child(
                            div()
                                .w(px(100.))
                                .child(field(1, label("shell.routes.prefix"))),
                        )
                    }),
            );
            if let Some((a, prefix)) = f.target(cx) {
                let range = if prefix < 32 {
                    format!(
                        "{} – {}   ·   {} {}",
                        routes::network(a, prefix),
                        routes::end(a, prefix),
                        1u64 << (32 - prefix),
                        label("shell.routes.addresses")
                    )
                } else {
                    format!("{a}/32")
                };
                box_ = box_.child(div().text_size(theme::font(12.)).text_color(p.muted).child(
                    format!(
                        "{} {}   ·   {}",
                        label("shell.routes.netmask"),
                        routes::mask(prefix),
                        range
                    ),
                ));
            }
            box_ = box_
                .child(
                    div()
                        .flex()
                        .gap_3()
                        .child(field(2, label("shell.routes.gateway")))
                        .child(
                            div()
                                .w(px(100.))
                                .child(field(3, label("shell.routes.metric"))),
                        ),
                )
                .child(label("shell.routes.adapter"));
            let mut cards = div().id("route-cards").max_h(px(105.)).overflow_y_scroll();
            for (i, c) in ui.data.cards.iter().enumerate() {
                cards = cards.child(
                    div()
                        .id(("route-card", i))
                        .flex()
                        .gap_2()
                        .items_center()
                        .h(px(32.))
                        .px_2()
                        .rounded(px(4.))
                        .hover(move |d| d.bg(p.hover))
                        .when(f.card == i, |d| {
                            d.bg(p.accent.opacity(0.14))
                                .child(icon("CheckIcon", p.accent).size(px(14.)))
                        })
                        .child(format!(
                            "{}   ·   {}/{}   ·   #{}",
                            c.name, c.ip, c.prefix, c.index
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(f) = &mut this.routes.form {
                                f.card = i;
                                f.error = "";
                                cx.notify()
                            }
                        })),
                )
            }
            box_ = box_
                .child(cards)
                .child(field(4, label("shell.routes.optional")))
                .child(
                    div()
                        .id("route-keep")
                        .flex()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .size(px(16.))
                                .border_1()
                                .border_color(p.stroke_strong)
                                .rounded(px(3.))
                                .when(f.keep, |d| {
                                    d.bg(p.accent)
                                        .child(icon("CheckIcon", p.on_accent).size(px(14.)))
                                }),
                        )
                        .child(label("shell.routes.keep"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(f) = &mut this.routes.form {
                                f.keep = !f.keep;
                                cx.notify()
                            }
                        })),
                )
                .when(!f.error.is_empty(), |d| {
                    d.child(div().text_color(p.danger).child(notice(f.error)))
                })
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            btn("route-next", label("shell.routes.next"), Accent).on_click(
                                cx.listener(|this, _, _, cx| {
                                    if let Some(f) = &mut this.routes.form {
                                        match f.request(&this.routes.data, cx) {
                                            Ok(c) => this.routes.confirm = Some(c),
                                            Err(e) => f.error = e,
                                        }
                                        cx.notify()
                                    }
                                }),
                            ),
                        )
                        .child(cancel),
                );
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(black().opacity(0.32))
                .flex()
                .items_center()
                .justify_center()
                .child(box_)
                .into_any_element(),
        )
    }
}
fn example() -> Snapshot {
    let card = Card {
        index: 7,
        ip: "192.0.2.8".parse().unwrap(),
        prefix: 24,
        name: label("shell.routes.ethernet"),
    };
    let mut rows = vec![];
    for (dest, gateway, metric) in [
        ("198.51.100.5/32", "192.0.2.2", 1),
        ("0.0.0.0/0", "192.0.2.1", 10),
        ("192.0.2.0/24", "0.0.0.0", 256),
        ("192.0.2.8/32", "0.0.0.0", 256),
        ("192.0.2.255/32", "0.0.0.0", 256),
        ("224.0.0.0/4", "0.0.0.0", 256),
    ] {
        rows.push(Route {
            dest: dest.into(),
            gateway: gateway.parse().unwrap(),
            metric,
            index: 7,
            manual: metric == 1,
            keep: metric == 1,
            alias: card.name.clone(),
        })
    }
    Snapshot {
        cards: vec![card],
        rows,
    }
}

#[cfg(test)]
mod tests {
    use super::RoutePage;

    #[test]
    fn route_refresh_preserves_the_footer_while_reading() {
        for status in ["", "ok", "readError", "writeError"] {
            let mut page = RoutePage {
                status,
                ..Default::default()
            };
            page.begin_request(false);
            assert!(page.busy);
            assert_eq!(page.status, status);
        }
    }

    #[test]
    fn route_selection_survives_reordering_but_not_replacement() {
        let mut page = RoutePage::default();
        let mut data = super::example();
        let original = data.rows[0].clone();
        page.selected = Some(original.clone());
        data.rows.reverse();
        page.install_snapshot(data.clone());
        assert_eq!(page.selected.as_ref(), Some(&original));
        data.rows.last_mut().unwrap().metric += 1;
        page.install_snapshot(data);
        assert!(page.selected.is_none());
    }

    #[test]
    fn route_late_read_cannot_replace_dialog_or_write() {
        let mut page = RoutePage::default();
        page.begin_request(false);
        assert!(!page.writing);
        page.confirm = Some(super::Change::new(
            Some(super::example().rows.remove(0)),
            None,
            None,
        ));
        assert!(!page.finish_request(page.request_id));
        assert!(!page.busy);
        assert!(page.dialog_open());
        page.close();
        page.begin_request(false);
        let old = page.request_id;
        page.begin_request(true);
        assert!(!page.finish_request(old));
        assert!(page.writing && page.busy);
        assert!(page.finish_request(page.request_id));
        assert!(!page.writing && !page.busy);
    }

    #[test]
    fn route_write_still_reports_progress() {
        let mut page = RoutePage::default();
        page.begin_request(true);
        assert!(page.busy);
        assert_eq!(page.status, "busy");
    }
}
