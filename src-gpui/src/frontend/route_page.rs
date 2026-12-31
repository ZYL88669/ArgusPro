//! Native IPv4 default-route management, sharing the Connections page palette and controls.
mod model;
#[path = "route_standard.rs"]
mod route_standard;

use super::*;
use crate::routes::{
    self, Card, Route, Snapshot,
    defaults::{self, Guard, Metric, Plan},
};
use model::{Analysis, Draft, InterfaceMode, Preview, Role};
use widgets::ButtonExt as _;
use widgets::Tone::{Accent, Danger, Plain};

fn notice(key: &str) -> String {
    match key {
        "adapter" | "adapterError" => label("shell.routes.adapterError"),
        "invalid" => label("shell.routes.invalid"),
        "duplicate" => label("shell.routes.duplicate"),
        "readError" => label("shell.routes.readError"),
        "writeError" => label("shell.routes.writeError"),
        "stale" => label("shell.routes.stale"),
        "cancelled" => label("shell.routes.cancelled"),
        "protected" => label("shell.routes.protected"),
        "timeout" => label("shell.routes.timeout"),
        "rollbackError" => label("shell.routes.rollbackError"),
        "ok" => label("shell.routes.verified"),
        "rolledBack" => label("shell.routes.rolledBack"),
        "reading" => label("shell.routes.reading"),
        "busy" => label("shell.routes.busy"),
        "test" => label("shell.routes.test"),
        "readOnly" => label("shell.routes.readOnly"),
        "gatewayEmpty" => label("shell.routes.gatewayEmpty"),
        "gatewayInvalid" => label("shell.routes.gatewayInvalid"),
        "gatewaySubnet" => label("shell.routes.gatewaySubnet"),
        "gatewayEndpoint" => label("shell.routes.gatewayEndpoint"),
        "metricRange" => label("shell.routes.metricRange"),
        "interfaceMetricRange" => label("shell.routes.interfaceMetricRange"),
        "noteTooLong" => label("shell.routes.noteTooLong"),
        "unchanged" => label("shell.routes.unchanged"),
        "alreadyAuto" => label("shell.routes.alreadyAuto"),
        "alreadyPreferred" => label("shell.routes.alreadyPreferred"),
        "sameNic" => label("shell.routes.sameNic"),
        "cannotReach" => label("shell.routes.cannotReach"),
        "lastDefault" => label("shell.routes.lastDefault"),
        "metricUnknown" => label("shell.routes.metricUnknown"),
        "noAdapters" => label("shell.routes.noAdapters"),
        "notConnected" => label("shell.routes.notConnected"),
        _ => String::new(),
    }
}

fn is_default(route: &Route) -> bool {
    route.dest == model::DESTINATION
}

fn plan_changes(plan: &Plan) -> bool {
    plan.before != plan.after || plan.new_metric != Metric::Unchanged
}

fn custom_route(route: &Route, snapshot: &Snapshot) -> bool {
    (is_default(route) && route.manual) || snapshot.editable(route)
}

#[derive(Default)]
pub(super) struct RoutePage {
    data: Snapshot,
    analysis: Analysis,
    unknown_interfaces: HashSet<u32>,
    busy: bool,
    writing: bool,
    request_id: u64,
    loaded: bool,
    status: &'static str,
    grouped: bool,
    hide: bool,
    filter: u8,
    selected: Option<Route>,
    standard: route_standard::Editor,
    form: Option<Form>,
    metric_form: Option<MetricForm>,
    confirm: Option<Confirm>,
    pending: Option<Pending>,
    countdown: Option<Task<()>>,
    sort: usize,
    desc: bool,
}

struct Form {
    original: Option<Route>,
    fields: Vec<Entity<InputState>>,
    card: Option<Card>,
    interface_mode: InterfaceMode,
    keep: bool,
    error: &'static str,
    _watch: Vec<Subscription>,
}

struct MetricForm {
    route: Route,
    mode: InterfaceMode,
    fields: Vec<Entity<InputState>>,
    error: &'static str,
    _watch: Vec<Subscription>,
}

struct Confirm {
    title: String,
    before: Vec<(String, String)>,
    after: Vec<(String, String)>,
    note: String,
    danger: bool,
    apply: String,
    plan: Plan,
    note_value: Option<String>,
    selected_before: Option<Route>,
}

enum PendingBackend {
    Starting,
    Live(Guard),
    Simulated,
    Finalizing,
}

const ROLLBACK_SECONDS: u8 = 15;

struct Pending {
    backend: PendingBackend,
    connected: bool,
    seconds: u8,
    finishing: bool,
    timed_out: bool,
    plan: Plan,
    note_value: Option<String>,
    before: Snapshot,
    before_unknown: HashSet<u32>,
    after: Snapshot,
    after_unknown: HashSet<u32>,
    selected_before: Option<Route>,
}

impl RoutePage {
    pub(super) fn dialog_open(&self) -> bool {
        self.standard.open()
            || self.form.is_some()
            || self.metric_form.is_some()
            || self.confirm.is_some()
    }

    pub(super) fn poll_ready(&self) -> bool {
        !self.busy && !self.writing && self.pending.is_none() && !self.dialog_open()
    }

    fn begin_request(&mut self, writing: bool) {
        self.request_id = self.request_id.wrapping_add(1);
        self.busy = true;
        self.writing = writing;
        if writing {
            self.status = "busy";
        }
    }

    fn finish_request(&mut self, id: u64) -> bool {
        if self.request_id != id {
            return false;
        }
        self.busy = false;
        self.writing = false;
        if self.status == "reading" {
            self.status = "";
        }
        !self.dialog_open() && self.pending.is_none()
    }

    fn install_snapshot(&mut self, snapshot: Snapshot) {
        self.selected = self
            .selected
            .take()
            .filter(|row| snapshot.rows.contains(row));
        self.data = snapshot;
        self.unknown_interfaces.clear();
        self.reanalyze();
        self.loaded = true;
    }

    fn install_preview(&mut self, preview: Preview) {
        self.selected = self
            .selected
            .take()
            .filter(|row| preview.snapshot.rows.contains(row));
        self.data = preview.snapshot;
        self.unknown_interfaces = preview.unknown;
        self.reanalyze();
        self.loaded = true;
    }

    fn reanalyze(&mut self) {
        let previous = self.analysis.preferred.clone();
        self.analysis = Analysis::compute(&self.data, &self.unknown_interfaces, previous.as_ref());
    }

    pub(super) fn report(&self) -> serde_json::Value {
        let editor = self.standard.editor().or_else(|| {
            if self.form.is_some() {
                Some(
                    if self
                        .form
                        .as_ref()
                        .is_some_and(|form| form.original.is_some())
                    {
                        "edit"
                    } else {
                        "add"
                    },
                )
            } else if self.metric_form.is_some() {
                Some("metric")
            } else {
                None
            }
        });
        serde_json::json!({
            "selected": self.selected.as_ref().map(|r| &r.dest),
            "editor": editor,
            "delete": self.confirm.as_ref().is_some_and(|c| c.plan.after.is_none())
                || self.standard.deleting(),
            "request": self.request_id,
            "pending": self.pending.is_some(),
            "countdown": self.pending.as_ref().map(|p| p.seconds),
            "connected": self.pending.as_ref().and_then(|p| {
                matches!(
                    &p.backend,
                    PendingBackend::Live(_) | PendingBackend::Simulated
                )
                    .then_some(p.connected)
            }),
            "defaults": self.data.rows.iter().filter(|r| is_default(r)).count(),
            "preferred": self.analysis.preferred.as_ref().map(|r| {
                serde_json::json!({
                    "gateway": r.gateway,
                    "index": r.index,
                    "tied": self.analysis.preferred_tied,
                })
            }),
        })
    }

    pub(super) fn close(&mut self) {
        self.standard.close();
        self.form = None;
        self.metric_form = None;
        self.confirm = None;
    }
}

impl Form {
    fn value(&self, i: usize, cx: &App) -> String {
        self.fields[i].read(cx).value().trim().to_string()
    }

    fn draft(&self, cx: &App) -> Draft {
        Draft {
            original: self.original.clone(),
            card: self.card.clone(),
            gateway: self.value(0, cx),
            route_metric: self.value(1, cx),
            interface_mode: self.interface_mode,
            interface_metric: self.value(2, cx),
            keep: self.keep,
            note: self.value(3, cx),
        }
    }
}

fn parse_manual_metric(text: &str) -> Option<u32> {
    let raw = text.trim();
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u32>()
        .ok()
        .filter(|value| (1..=9999).contains(value))
}

fn parse_route_metric(text: &str) -> Option<u32> {
    let raw = text.trim();
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u32>().ok().filter(|value| *value <= 9999)
}

fn interface_mode_text(interface: Option<&defaults::Interface>, unknown: bool) -> String {
    let Some(interface) = interface else {
        return label("shell.routes.metricUnknown");
    };
    if interface.automatic {
        if unknown {
            format!(
                "{} · {}",
                label("shell.routes.automatic"),
                label("shell.routes.systemDecided")
            )
        } else {
            format!("{} {}", label("shell.routes.automatic"), interface.metric)
        }
    } else {
        format!("{} {}", label("shell.routes.manualMode"), interface.metric)
    }
}

fn metric_total_text(route: &Route, analysis: &Analysis, unknown: &HashSet<u32>) -> String {
    if !is_default(route) {
        return route.metric.to_string();
    }
    if let Some(total) = analysis.total(route) {
        return total.to_string();
    }
    let interface = analysis.interface(route.index);
    if interface.is_some_and(|interface| interface.automatic) || unknown.contains(&route.index) {
        label("shell.routes.systemDecided")
    } else {
        label("shell.routes.unknown")
    }
}

fn preferred_summary(analysis: &Analysis) -> String {
    match &analysis.preferred {
        Some(route) => {
            let total = analysis
                .total(route)
                .map(|value| value.to_string())
                .unwrap_or_else(|| label("shell.routes.unknown"));
            if analysis.preferred_tied {
                format!(
                    "{} · {} {} · {}",
                    route.alias,
                    label("shell.routes.totalMetric"),
                    total,
                    label("shell.routes.preferredTied")
                )
            } else {
                format!(
                    "{} · {} {}",
                    route.alias,
                    label("shell.routes.totalMetric"),
                    total
                )
            }
        }
        None if analysis.uncertain => label("shell.routes.unknown"),
        None if analysis.preferred_tied => label("shell.routes.tiedLowest"),
        None => label("shell.routes.notSet"),
    }
}

fn card_line(card: &Card, interface: Option<&defaults::Interface>, unknown: bool) -> String {
    let connection = match interface {
        Some(interface) if interface.connected => label("shell.routes.adapterConnected"),
        Some(_) => label("shell.routes.notConnected"),
        None => label("shell.routes.unknown"),
    };
    format!(
        "{} · {}/{} · #{} · {} · {}",
        card.name,
        card.ip,
        card.prefix,
        card.index,
        connection,
        interface_mode_text(interface, unknown)
    )
}

fn route_card<'a>(snapshot: &'a Snapshot, route: &Route) -> Option<&'a Card> {
    let mut matched: Option<&Card> = None;
    for card in snapshot
        .cards
        .iter()
        .filter(|card| card.index == route.index && card.prefix <= 32)
    {
        if routes::network(card.ip, card.prefix) == routes::network(route.gateway, card.prefix)
            && matched.is_none_or(|best| card.prefix > best.prefix)
        {
            matched = Some(card);
        }
    }
    matched.or_else(|| snapshot.cards.iter().find(|card| card.index == route.index))
}

fn route_rows(
    snapshot: &Snapshot,
    route: &Route,
    analysis: &Analysis,
    unknown: &HashSet<u32>,
    note: &str,
) -> Vec<(String, String)> {
    let card = route_card(snapshot, route);
    let adapter = card.map_or_else(
        || format!("{} · #{}", route.alias, route.index),
        |card| {
            format!(
                "{} · {}/{} · #{}",
                card.name, card.ip, card.prefix, card.index
            )
        },
    );
    vec![
        (
            label("shell.routes.target"),
            label("shell.routes.defaultDestination"),
        ),
        (label("shell.routes.adapter"), adapter),
        (label("shell.routes.gateway"), route.gateway.to_string()),
        (
            label("shell.routes.routeMetricValue"),
            route.metric.to_string(),
        ),
        (
            label("shell.routes.interfaceMetric"),
            interface_mode_text(
                analysis.interface(route.index),
                unknown.contains(&route.index),
            ),
        ),
        (
            label("shell.routes.totalMetricValue"),
            metric_total_text(route, analysis, unknown),
        ),
        (
            label("shell.routes.notes"),
            if note.is_empty() {
                "—".to_string()
            } else {
                note.to_string()
            },
        ),
        (
            label("shell.routes.keep"),
            if route.keep {
                label("shell.routes.yes")
            } else {
                label("shell.routes.no")
            },
        ),
    ]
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
        if self.routes.standard.open() {
            return self.standard_key(key, w, cx);
        }
        if self.routes.pending.is_some() {
            return true;
        }
        if self.routes.dialog_open() {
            if key == "escape" {
                let has_form = self.routes.form.is_some() || self.routes.metric_form.is_some();
                if self.routes.confirm.take().is_none() || !has_form {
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
                cx.notify();
            }
            _ => return false,
        }
        true
    }

    pub(super) fn route_refresh(&mut self, cx: &mut Context<Self>) {
        if self.split.tab
            || self.routes.busy
            || self.routes.writing
            || self.routes.pending.is_some()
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
        self.route_read_request(cx);
    }

    fn route_read_request(&mut self, cx: &mut Context<Self>) {
        if self.routes.writing || self.routes.busy || self.routes.pending.is_some() {
            return;
        }
        self.routes.begin_request(false);
        let request_id = self.routes.request_id;
        let task = cx
            .background_executor()
            .spawn(async move { routes::read() });
        cx.spawn(async move |this, cx| {
            let fresh = task.await;
            let _ = this.update(cx, |this, cx| {
                if !this.routes.finish_request(request_id) {
                    return;
                }
                match fresh {
                    Err(error) => {
                        this.routes.status = error;
                        this.routes.selected = None;
                        this.routes.loaded = false;
                        this.routes.data = Snapshot::default();
                        this.routes.unknown_interfaces.clear();
                        this.routes.analysis = Analysis::default();
                    }
                    Ok(snapshot) => {
                        this.routes.install_snapshot(snapshot);
                        this.routes.status = "";
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn route_open_form(&mut self, old: Option<Route>, window: &mut Window, cx: &mut Context<Self>) {
        if self.routes.writing
            || self.routes.pending.is_some()
            || !self.routes.loaded
            || self.routes.busy
        {
            return;
        }
        if let Some(route) = &old {
            if !is_default(route) {
                if self.routes.data.editable(route) && self.routes.data.rows.contains(route) {
                    self.standard_action(2, window, cx);
                } else {
                    self.routes.status = "readOnly";
                }
                cx.notify();
                return;
            }
            if !self.routes.data.rows.contains(route) {
                self.routes.status = "stale";
                cx.notify();
                return;
            }
            if !route.manual {
                self.routes.status = "protected";
                cx.notify();
                return;
            }
        }
        let notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
        let card = old
            .as_ref()
            .and_then(|route| route_card(&self.routes.data, route))
            .or_else(|| {
                self.routes
                    .data
                    .cards
                    .iter()
                    .find(|card| {
                        self.routes
                            .analysis
                            .interface(card.index)
                            .is_some_and(|interface| interface.connected)
                    })
                    .or_else(|| self.routes.data.cards.first())
            })
            .cloned();
        let interface = card
            .as_ref()
            .and_then(|card| self.routes.analysis.interface(card.index));
        let mode = interface.map_or(InterfaceMode::Manual, |interface| {
            if interface.automatic {
                InterfaceMode::Auto
            } else {
                InterfaceMode::Manual
            }
        });
        let manual_metric = interface
            .filter(|interface| {
                !interface.automatic && !self.routes.unknown_interfaces.contains(&interface.index)
            })
            .map(|interface| interface.metric.to_string())
            .unwrap_or_default();
        let values = [
            old.as_ref()
                .map(|route| route.gateway.to_string())
                .unwrap_or_default(),
            old.as_ref()
                .map(|route| route.metric.to_string())
                .unwrap_or_else(|| "1".into()),
            manual_metric,
            old.as_ref()
                .and_then(|route| notes.get(&route.key()).cloned())
                .unwrap_or_default(),
        ];
        let mut watch = Vec::new();
        let fields =
            values
                .into_iter()
                .map(|value| {
                    let field = cx.new(|cx| {
                        let mut state = InputState::new(window, cx);
                        state.set_value(value, window, cx);
                        state
                    });
                    watch.push(
                        cx.subscribe_in(&field, window, |this, _, event, window, cx| match event {
                            InputEvent::Change => {
                                if let Some(form) = &mut this.routes.form {
                                    form.error = "";
                                }
                                cx.notify();
                            }
                            InputEvent::PressEnter { .. } => {
                                this.route_form_next(cx);
                                window.refresh();
                            }
                            _ => {}
                        }),
                    );
                    field
                })
                .collect::<Vec<_>>();
        let keep = old.as_ref().is_none_or(|route| route.keep);
        fields[0].read(cx).focus_handle(cx).focus(window, cx);
        self.routes.form = Some(Form {
            original: old,
            fields,
            card,
            interface_mode: mode,
            keep,
            error: "",
            _watch: watch,
        });
        cx.notify();
    }

    fn route_form_next(&mut self, cx: &mut Context<Self>) {
        if self.routes.busy || self.routes.writing || self.routes.pending.is_some() {
            return;
        }
        let draft = match &self.routes.form {
            Some(form) => form.draft(cx),
            None => return,
        };
        let plan = match draft.plan(&self.routes.data, &self.routes.unknown_interfaces) {
            Ok(plan) => plan,
            Err(error) => {
                if let Some(form) = &mut self.routes.form {
                    form.error = error;
                }
                cx.notify();
                return;
            }
        };
        if !plan_changes(&plan) {
            let unchanged = plan.before.as_ref().is_none_or(|route| {
                let notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
                notes
                    .get(&route.key())
                    .is_none_or(|note| note.as_str() == draft.note.trim())
            });
            if unchanged {
                if let Some(form) = &mut self.routes.form {
                    form.error = "unchanged";
                }
                cx.notify();
                return;
            }
        } else if let Err(error) = defaults::check(&plan, &self.routes.data) {
            if let Some(form) = &mut self.routes.form {
                form.error = error;
            }
            cx.notify();
            return;
        }
        let confirm = self.route_form_confirm(&plan, draft.note.trim());
        self.routes.confirm = Some(confirm);
        cx.notify();
    }

    fn route_open_metric_form(
        &mut self,
        route: Route,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.routes.busy || self.routes.writing || self.routes.pending.is_some() {
            return;
        }
        if !is_default(&route) {
            if self.routes.data.editable(&route) && self.routes.data.rows.contains(&route) {
                self.routes.status = "invalid";
            } else {
                self.routes.status = "readOnly";
            }
            cx.notify();
            return;
        }
        if !self.routes.data.rows.contains(&route) {
            self.routes.status = "stale";
            cx.notify();
            return;
        }
        let Some(interface) = self.routes.analysis.interface(route.index).cloned() else {
            self.routes.status = "metricUnknown";
            cx.notify();
            return;
        };
        let mode = if interface.automatic {
            InterfaceMode::Auto
        } else {
            InterfaceMode::Manual
        };
        let value = if self.routes.unknown_interfaces.contains(&interface.index) {
            String::new()
        } else {
            interface.metric.to_string()
        };
        let field = cx.new(|cx| {
            let mut state = InputState::new(window, cx);
            state.set_value(value, window, cx);
            state
        });
        let watch = cx.subscribe_in(&field, window, |this, _, event, window, cx| match event {
            InputEvent::Change => {
                if let Some(form) = &mut this.routes.metric_form {
                    form.error = "";
                }
                cx.notify();
            }
            InputEvent::PressEnter { .. } => {
                this.route_metric_next(cx);
                window.refresh();
            }
            _ => {}
        });
        field.read(cx).focus_handle(cx).focus(window, cx);
        self.routes.metric_form = Some(MetricForm {
            route,
            mode,
            fields: vec![field],
            error: "",
            _watch: vec![watch],
        });
        cx.notify();
    }

    fn route_metric_next(&mut self, cx: &mut Context<Self>) {
        if self.routes.busy || self.routes.writing || self.routes.pending.is_some() {
            return;
        }
        let Some(form) = &self.routes.metric_form else {
            return;
        };
        let value = form.fields[0].read(cx).value().to_string();
        let plan = match model::adjust_metric_plan(
            &self.routes.data,
            &form.route,
            form.mode,
            &value,
            &self.routes.unknown_interfaces,
        ) {
            Ok(plan) => plan,
            Err(error) => {
                if let Some(form) = &mut self.routes.metric_form {
                    form.error = error;
                }
                cx.notify();
                return;
            }
        };
        if let Err(error) = defaults::check(&plan, &self.routes.data) {
            if let Some(form) = &mut self.routes.metric_form {
                form.error = error;
            }
            cx.notify();
            return;
        }
        self.routes.confirm = Some(self.route_metric_confirm(&plan, false));
        cx.notify();
    }

    pub(super) fn route_action(&mut self, action: u8, w: &mut Window, cx: &mut Context<Self>) {
        if self.nav.page != Page::Routes || self.split.dialog() {
            return;
        }
        match action {
            17 => {
                self.route_finish_pending(false, false, cx);
                cx.notify();
                return;
            }
            18 => {
                self.route_finish_pending(true, false, cx);
                cx.notify();
                return;
            }
            _ => {}
        }
        if self.routes.dialog_open() {
            return;
        }
        if matches!(action, 8 | 9) {
            if self.routes.pending.is_some() || self.routes.busy || self.routes.writing {
                return;
            }
            self.split.tab = action == 9;
            if self.split.tab {
                self.split_init()
            } else {
                self.route_refresh(cx)
            }
            cx.notify();
            return;
        }
        if self.routes.pending.is_some() || self.routes.writing {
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
        match action {
            4 => self.routes.grouped = true,
            5 => self.routes.grouped = false,
            6 => self.routes.hide = !self.routes.hide,
            7 => self.routes.filter = (self.routes.filter + 1) % 3,
            _ => {}
        }
        if matches!(action, 4..=7) {
            cx.notify();
            return;
        }
        if self.routes.busy {
            return;
        }
        match action {
            1 | 2 | 3 => {
                self.standard_action(action, w, cx);
                return;
            }
            _ => {}
        }
        let route = self.route_selected();
        match action {
            0 | 16 => {
                self.routes.status = "reading";
                self.route_refresh(cx);
            }
            10 => self.route_open_form(None, w, cx),
            11 | 15 => {
                let Some(route) = route else {
                    if self.routes.loaded {
                        self.routes.status = "stale";
                    }
                    cx.notify();
                    return;
                };
                if !is_default(&route) {
                    if self.routes.data.editable(&route) && self.routes.data.rows.contains(&route) {
                        self.standard_action(if action == 11 { 2 } else { 3 }, w, cx);
                    } else {
                        self.routes.status = "readOnly";
                    }
                } else if !route.manual {
                    self.routes.status = "protected";
                } else if action == 11 {
                    self.route_open_form(Some(route), w, cx);
                } else {
                    match model::delete_plan(&self.routes.data, &route) {
                        Err(error) => self.routes.status = error,
                        Ok(plan) => match defaults::check(&plan, &self.routes.data) {
                            Err(error) => self.routes.status = error,
                            Ok(()) => {
                                self.routes.confirm = Some(self.route_delete_confirm(&plan));
                            }
                        },
                    }
                }
            }
            12 => {
                let Some(route) = route else {
                    self.routes.status = "stale";
                    cx.notify();
                    return;
                };
                match model::preferred_plan(
                    &self.routes.data,
                    &route,
                    &self.routes.unknown_interfaces,
                ) {
                    Err(error) => self.routes.status = error,
                    Ok(plan) => match defaults::check(&plan, &self.routes.data) {
                        Err(error) => self.routes.status = error,
                        Ok(()) => {
                            self.routes.confirm = Some(self.route_preferred_confirm(&plan));
                        }
                    },
                }
            }
            13 => {
                let Some(route) = route else {
                    self.routes.status = "stale";
                    cx.notify();
                    return;
                };
                self.route_open_metric_form(route, w, cx);
            }
            14 => {
                let Some(route) = route else {
                    self.routes.status = "stale";
                    cx.notify();
                    return;
                };
                match model::adjust_metric_plan(
                    &self.routes.data,
                    &route,
                    InterfaceMode::Auto,
                    "",
                    &self.routes.unknown_interfaces,
                ) {
                    Err(error) => self.routes.status = error,
                    Ok(plan) => match defaults::check(&plan, &self.routes.data) {
                        Err(error) => self.routes.status = error,
                        Ok(()) => {
                            self.routes.confirm = Some(self.route_metric_confirm(&plan, true));
                        }
                    },
                }
            }
            _ => {}
        }
        cx.notify();
    }

    fn route_selected(&self) -> Option<Route> {
        self.routes.selected.as_ref().and_then(|selected| {
            self.routes
                .data
                .rows
                .iter()
                .find(|route| *route == selected)
                .cloned()
        })
    }

    fn route_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let blocked = self.routes.pending.is_some() || self.routes.busy || self.routes.writing;
        let selected = self.route_selected();
        let default = selected.as_ref().filter(|route| is_default(route));
        if default.is_none() {
            let mut items = vec![MenuItem::new(
                label("shell.routes.add"),
                FrontendAction::Route(1),
            )];
            if selected
                .as_ref()
                .is_some_and(|route| self.routes.data.editable(route))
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
            self.open_popup(items, window, cx);
            return;
        }
        let non_default_reason = if selected.is_some() {
            "shell.routes.reasonOnlyDefault"
        } else {
            "shell.routes.reasonNoSelection"
        };
        let mut items = Vec::new();
        items.push(
            MenuItem::new(label("shell.routes.addDefault"), FrontendAction::Route(10))
                .icon("PlusIcon")
                .disabled(blocked)
                .detail(if blocked {
                    label("shell.routes.reasonPending")
                } else {
                    String::new()
                }),
        );
        let edit_error: Option<String> = if blocked {
            Some(label("shell.routes.reasonPending"))
        } else if default.is_none() {
            Some(label(non_default_reason))
        } else if default.is_some_and(|route| !route.manual) {
            Some(label("shell.routes.reasonProtected"))
        } else {
            None
        };
        items.push(
            MenuItem::new(label("shell.routes.editDefault"), FrontendAction::Route(11))
                .icon("NoteIcon")
                .disabled(edit_error.is_some())
                .detail(edit_error.unwrap_or_default()),
        );
        items.push(MenuItem::separator());
        let preferred_error: Option<String> = if blocked {
            Some(label("shell.routes.reasonPending"))
        } else if let Some(route) = default {
            let interface = self.routes.analysis.interface(route.index);
            if interface.is_none() {
                Some(label("shell.routes.reasonUnknownMetric"))
            } else if !interface.is_some_and(|interface| interface.connected) {
                Some(label("shell.routes.reasonDisconnected"))
            } else if self.routes.analysis.role(route) == Role::Preferred {
                Some(label("shell.routes.reasonAlreadyPreferred"))
            } else {
                model::preferred_plan(&self.routes.data, route, &self.routes.unknown_interfaces)
                    .err()
                    .map(|error| label(preferred_reason(error)))
            }
        } else {
            Some(label(non_default_reason))
        };
        items.push(
            MenuItem::new(
                label("shell.routes.setPreferred"),
                FrontendAction::Route(12),
            )
            .icon("StarIcon")
            .disabled(preferred_error.is_some())
            .detail(preferred_error.unwrap_or_default()),
        );
        let metric_error: Option<String> = if blocked {
            Some(label("shell.routes.reasonPending"))
        } else if default.is_none() {
            Some(label(non_default_reason))
        } else if default.is_some_and(|route| self.routes.analysis.interface(route.index).is_none())
        {
            Some(label("shell.routes.reasonUnknownMetric"))
        } else {
            None
        };
        items.push(
            MenuItem::new(
                label("shell.routes.adjustMetric"),
                FrontendAction::Route(13),
            )
            .icon("TransferIcon")
            .disabled(metric_error.is_some())
            .detail(metric_error.unwrap_or_default()),
        );
        let restore_error: Option<String> = if blocked {
            Some(label("shell.routes.reasonPending"))
        } else if default.is_none() {
            Some(label(non_default_reason))
        } else if default.is_some_and(|route| {
            self.routes
                .analysis
                .interface(route.index)
                .is_some_and(|interface| interface.automatic)
        }) {
            Some(label("shell.routes.reasonAuto"))
        } else if default.is_some_and(|route| self.routes.analysis.interface(route.index).is_none())
        {
            Some(label("shell.routes.reasonUnknownMetric"))
        } else {
            None
        };
        items.push(
            MenuItem::new(label("shell.routes.restoreAuto"), FrontendAction::Route(14))
                .icon("ResetIcon")
                .disabled(restore_error.is_some())
                .detail(restore_error.unwrap_or_default()),
        );
        items.push(MenuItem::separator());
        let default_count = self
            .routes
            .data
            .rows
            .iter()
            .filter(|item| is_default(item))
            .count();
        let delete_error: Option<String> = if blocked {
            Some(label("shell.routes.reasonPending"))
        } else if let Some(route) = default {
            if !route.manual {
                Some(label("shell.routes.reasonProtected"))
            } else if default_count <= 1 {
                Some(label("shell.routes.reasonLastDefault"))
            } else {
                match model::delete_plan(&self.routes.data, route) {
                    Err(error) => Some(notice(error)),
                    Ok(_) => None,
                }
            }
        } else {
            Some(label(non_default_reason))
        };
        items.push(
            MenuItem::new(
                label("shell.routes.removeDefault"),
                FrontendAction::Route(15),
            )
            .icon("TrashIcon")
            .danger()
            .disabled(delete_error.is_some())
            .detail(delete_error.unwrap_or_default()),
        );
        items.push(MenuItem::separator());
        items.push(
            MenuItem::new(label("shell.routes.refresh"), FrontendAction::Route(16))
                .icon("RefreshIcon")
                .disabled(blocked)
                .detail(if blocked {
                    label("shell.routes.reasonPending")
                } else {
                    String::new()
                }),
        );
        self.open_popup(items, window, cx);
    }

    pub(super) fn route_controls(&self, cx: &Context<Self>) -> Div {
        let ui = &self.routes;
        let pending = ui.pending.is_some() || ui.busy || ui.writing;
        let btn = |id: &'static str, glyph: &'static str, act, pressed, title: String| {
            self.tool_button(
                id,
                String::new(),
                Some(glyph),
                FrontendAction::Route(act),
                pressed,
                cx,
            )
            .inert_dimmed(pending)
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
                label("shell.routes.addDefault"),
            )
        };
        let add_action = if self.split.tab { 1 } else { 10 };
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
            .child(btn("routes-add", "PlusIcon", add_action, false, add))
    }

    pub(super) fn route_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if self.split.tab {
            return self.split_view(window, cx);
        }
        let p = self.nav.palette;
        let ui = &self.routes;
        let notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
        let query = self.process.query.trim().to_lowercase();
        let preferred = preferred_summary(&ui.analysis);
        let preferred_query = preferred.to_lowercase();
        let mut rows = ui
            .data
            .rows
            .iter()
            .filter(|route| {
                let protected = !custom_route(route, &ui.data);
                (!ui.hide || !(route.special() || ui.data.broadcast(route)))
                    && match ui.filter {
                        1 => !protected,
                        2 => protected,
                        _ => true,
                    }
                    && (query.is_empty()
                        || route.description().to_lowercase().contains(&query)
                        || notes
                            .get(&route.key())
                            .is_some_and(|note| note.to_lowercase().contains(&query))
                        || (is_default(route) && preferred_query.contains(&query)))
            })
            .collect::<Vec<_>>();
        rows.sort_by(|a, b| {
            let by = match ui.sort {
                1 => routes::parse(&a.dest)
                    .map(|value| value.1)
                    .cmp(&routes::parse(&b.dest).map(|value| value.1)),
                2 => a.gateway.cmp(&b.gateway),
                3 => a.alias.cmp(&b.alias),
                4 => ui
                    .analysis
                    .total(a)
                    .unwrap_or(u64::MAX)
                    .cmp(&ui.analysis.total(b).unwrap_or(u64::MAX)),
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
            [0.263, 0., 0.208, 0.16, 0.20, 0., 0.169]
        } else if width < 995. {
            [0.21, 0.165, 0.16, 0.13, 0.18, 0., 0.155]
        } else {
            [0.18, 0.145, 0.15, 0.13, 0.15, 0.12, 0.125]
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
                    .when(i == 4, |d| d.justify_end())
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
        let defaults = ui
            .data
            .rows
            .iter()
            .filter(|route| is_default(route))
            .count();
        let editable = ui
            .data
            .rows
            .iter()
            .filter(|route| custom_route(route, &ui.data))
            .count();
        let mut body = div()
            .id("route-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .pt_1()
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| {
                    this.routes.selected = None;
                    this.route_menu(window, cx);
                    cx.notify();
                }),
            );
        let mut group = None;
        for (n, &route) in rows.iter().enumerate() {
            if ui.grouped && group != Some(route.index) {
                group = Some(route.index);
                let connection = match ui.analysis.interface(route.index) {
                    Some(interface) if interface.connected => String::new(),
                    Some(_) => format!(" · {}", label("shell.routes.notConnected")),
                    None => format!(" · {}", label("shell.routes.unknown")),
                };
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py_1()
                        .text_size(theme::font(11.))
                        .text_color(p.muted)
                        .child(format!(
                            "{} · #{} · {}{}",
                            route.alias,
                            route.index,
                            interface_mode_text(
                                ui.analysis.interface(route.index),
                                ui.unknown_interfaces.contains(&route.index),
                            ),
                            connection
                        )),
                );
            }
            let default = is_default(route);
            let role = ui.analysis.role(route);
            let (kind, color) = if default {
                (label("shell.routes.default"), p.accent)
            } else if route.special() || ui.data.broadcast(route) {
                (
                    if route.dest.starts_with("224.") {
                        label("shell.routes.multicast")
                    } else {
                        label("shell.routes.broadcast")
                    },
                    p.faint,
                )
            } else if route.manual {
                (
                    if route.keep {
                        label("shell.routes.persistent")
                    } else {
                        label("shell.routes.temporary")
                    },
                    p.muted,
                )
            } else if route.gateway.is_unspecified() {
                (
                    if route.dest.ends_with("/32") {
                        label("shell.routes.local")
                    } else {
                        label("shell.routes.connected")
                    },
                    p.muted,
                )
            } else {
                (label("shell.routes.system"), p.muted)
            };
            let gateway = if route.gateway.is_unspecified() {
                label("shell.routes.onLink")
            } else {
                route.gateway.to_string()
            };
            let mask = routes::parse(&route.dest)
                .map(|(_, prefix)| routes::mask(prefix).to_string())
                .unwrap_or_default();
            let note = notes.get(&route.key()).cloned().unwrap_or_default();
            let left = route.clone();
            let right = route.clone();
            let mut line = div()
                .id(("route-row", n))
                .flex()
                .items_center()
                .h(px(40.))
                .rounded(px(4.))
                .text_size(theme::font(if compact { 12. } else { 13. }))
                .when(ui.selected.as_ref() == Some(route), |d| {
                    d.bg(p.accent.opacity(0.15))
                })
                .hover(move |d| d.bg(p.hover))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        this.routes.selected = Some(left.clone());
                        if event.click_count >= 2 {
                            if is_default(&left) {
                                this.route_open_form(Some(left.clone()), window, cx);
                            } else if !this.routes.busy
                                && !this.routes.writing
                                && this.routes.pending.is_none()
                            {
                                this.standard_action(2, window, cx);
                            }
                        }
                        cx.notify();
                    }),
                )
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, _, window, cx| {
                        this.routes.selected = Some(right.clone());
                        this.route_menu(window, cx);
                        cx.stop_propagation();
                        cx.notify();
                    }),
                );
            let metric_primary = if default {
                format!(
                    "{} {}",
                    label("shell.routes.totalMetric"),
                    metric_total_text(route, &ui.analysis, &ui.unknown_interfaces)
                )
            } else {
                route.metric.to_string()
            };
            let metric_secondary = if default {
                format!(
                    "{} {} + {}",
                    label("shell.routes.routeMetricShort"),
                    route.metric,
                    interface_mode_text(
                        ui.analysis.interface(route.index),
                        ui.unknown_interfaces.contains(&route.index)
                    )
                )
            } else {
                String::new()
            };
            for i in 0..7 {
                if widths[i] == 0. {
                    continue;
                }
                let cell_d = cell(i);
                let cell_d = match i {
                    0 => cell_d
                        .child(
                            icon(if default { "GlobeIcon" } else { "NetworkIcon" }, p.muted)
                                .size(px(15.)),
                        )
                        .child(div().truncate().child(route.dest.clone())),
                    1 => cell_d
                        .text_color(p.muted)
                        .font_family(theme::mono_font())
                        .child(div().truncate().child(mask.clone())),
                    2 => cell_d
                        .when(!route.gateway.is_unspecified(), |d| {
                            d.font_family(theme::mono_font())
                        })
                        .child(div().truncate().child(gateway.clone())),
                    3 => cell_d.child(div().truncate().child(route.alias.clone())),
                    4 => cell_d
                        .flex_col()
                        .items_end()
                        .gap(px(0.))
                        .child(
                            div()
                                .when(default, |d| d.font_weight(FontWeight::SEMIBOLD))
                                .child(metric_primary.clone()),
                        )
                        .when(default, |d| {
                            d.child(
                                div()
                                    .text_size(theme::font(10.5))
                                    .text_color(p.muted)
                                    .truncate()
                                    .child(metric_secondary.clone()),
                            )
                        }),
                    5 => cell_d.text_color(p.muted).child(div().truncate().child(
                        if note.is_empty() {
                            "—".into()
                        } else {
                            note.clone()
                        },
                    )),
                    _ => {
                        let mut tags = Vec::new();
                        if default {
                            match role {
                                Role::Preferred => {
                                    tags.push((label("shell.routes.preferred"), true))
                                }
                                Role::PreferredTied => {
                                    tags.push((label("shell.routes.preferredTied"), true))
                                }
                                Role::Tied => tags.push((label("shell.routes.tiedLowest"), false)),
                                Role::Disconnected => {
                                    tags.push((label("shell.routes.notConnected"), false))
                                }
                                Role::Unknown => tags.push((label("shell.routes.unknown"), false)),
                                Role::None => {}
                            }
                        }
                        let mut type_box = div()
                            .flex()
                            .flex_col()
                            .items_start()
                            .gap(px(1.))
                            .min_w_0()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .child(div().size(px(7.)).rounded_full().bg(color))
                                    .child(div().truncate().child(kind.clone())),
                            );
                        if !tags.is_empty() {
                            let mut tag_row = div().flex().items_center().gap(px(4.));
                            for (tag, preferred) in tags {
                                tag_row = tag_row.child(
                                    div()
                                        .rounded(px(3.))
                                        .px(px(4.))
                                        .text_size(theme::font(9.5))
                                        .when(preferred, |d| {
                                            d.bg(p.control_checked).text_color(p.accent)
                                        })
                                        .when(!preferred, |d| {
                                            d.bg(p.layer_strong).text_color(p.muted)
                                        })
                                        .child(tag),
                                );
                            }
                            type_box = type_box.child(tag_row);
                        }
                        cell_d.child(type_box)
                    }
                };
                line = line.child(cell_d);
            }
            body = body.child(line);
        }
        if total == 0 {
            let mut empty = div()
                .flex()
                .flex_col()
                .items_start()
                .gap_2()
                .p_4()
                .text_color(p.muted)
                .child(if !ui.loaded && ui.busy && ui.status.is_empty() {
                    label("shell.routes.reading")
                } else if !ui.loaded {
                    notice("readError")
                } else {
                    label("shell.routes.empty")
                });
            if ui.loaded {
                empty = empty.child(
                    self.btn_small(
                        "routes-empty-add",
                        label("shell.routes.addDefault"),
                        Some("PlusIcon"),
                        Accent,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.route_action(10, window, cx);
                    })),
                );
            }
            body = body.child(empty);
        }
        let hint = if !ui.status.is_empty() {
            notice(ui.status)
        } else {
            format!("{} · {}", preferred, label("shell.routes.hintDefault"))
        };
        let footer = div()
            .flex()
            .flex_shrink_0()
            .justify_between()
            .gap_4()
            .px_3()
            .py_1p5()
            .border_t_1()
            .border_color(p.stroke)
            .text_size(theme::font(12.))
            .text_color(p.muted)
            .child(format!(
                "{} {total} · {} {defaults} · {} {editable}",
                label("shell.routes.routes"),
                label("shell.routes.default"),
                label("shell.routes.custom")
            ))
            .child(div().min_w_0().truncate().child(hint));
        let table = div()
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
            .child(footer);
        let mut root = div()
            .mx(px(12.))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2();
        if ui.pending.is_some() {
            root = root.child(self.route_pending_panel(cx));
        }
        if defaults == 0 && ui.loaded && total > 0 && ui.pending.is_none() {
            root = root.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(p.stroke)
                    .bg(p.layer)
                    .text_color(p.muted)
                    .child(label("shell.routes.noDefaults"))
                    .child(
                        self.btn_small(
                            "routes-no-defaults-add",
                            label("shell.routes.addDefault"),
                            Some("PlusIcon"),
                            Accent,
                        )
                        .flex_shrink_0()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.route_action(10, window, cx);
                        })),
                    ),
            );
        }
        root.child(table).into_any_element()
    }

    fn route_pending_panel(&self, cx: &Context<Self>) -> AnyElement {
        let p = self.nav.palette;
        let Some(pending) = &self.routes.pending else {
            return div().into_any_element();
        };
        let ready = matches!(
            &pending.backend,
            PendingBackend::Live(_) | PendingBackend::Simulated
        );
        let (heading, detail) = if matches!(&pending.backend, PendingBackend::Starting) {
            (
                label("shell.routes.pendingChecking"),
                label("shell.routes.pendingCheckingDetail"),
            )
        } else if matches!(&pending.backend, PendingBackend::Finalizing) {
            (
                label("shell.routes.pendingFinishing"),
                label("shell.routes.pendingFinishingDetail"),
            )
        } else if pending.connected {
            (
                label("shell.routes.localConnected"),
                label("shell.routes.localEgressHint"),
            )
        } else {
            (
                label("shell.routes.localDisconnected"),
                label("shell.routes.localEgressHint"),
            )
        };
        let countdown = if ready && !pending.finishing {
            tr!("shell.routes.secondsRollback", seconds = pending.seconds)
        } else {
            String::new()
        };
        let rollback = self
            .btn_small(
                "route-rollback-now",
                label("shell.routes.rollbackNow"),
                Some("ResetIcon"),
                Plain,
            )
            .inert_dimmed(!ready || pending.finishing)
            .on_click(cx.listener(|this, _, _, cx| {
                this.route_finish_pending(false, false, cx);
                cx.notify();
            }));
        let keep = self
            .btn_small(
                "route-keep-changes",
                label("shell.routes.keepChanges"),
                Some("CheckIcon"),
                Accent,
            )
            .inert_dimmed(!ready || pending.finishing)
            .on_click(cx.listener(|this, _, _, cx| {
                this.route_finish_pending(true, false, cx);
                cx.notify();
            }));
        div()
            .id("route-pending")
            .flex()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded(px(6.))
            .border_1()
            .border_color(p.stroke)
            .bg(p.layer)
            .child(
                icon(
                    if pending.connected && ready {
                        "CheckIcon"
                    } else {
                        "WarningIcon"
                    },
                    p.accent,
                )
                .size(px(18.)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.ink)
                            .child(heading),
                    )
                    .child(
                        div()
                            .text_size(theme::font(11.5))
                            .text_color(p.muted)
                            .child(detail),
                    ),
            )
            .when(!countdown.is_empty(), |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .text_size(theme::font(12.))
                        .text_color(p.accent)
                        .child(countdown),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_shrink_0()
                    .gap_2()
                    .child(rollback)
                    .child(keep),
            )
            .into_any_element()
    }

    fn route_form_confirm(&self, plan: &Plan, note: &str) -> Confirm {
        let preview = model::preview(&self.routes.data, &self.routes.unknown_interfaces, plan);
        let before_analysis = &self.routes.analysis;
        let after_analysis = Analysis::compute(
            &preview.snapshot,
            &preview.unknown,
            before_analysis.preferred.as_ref(),
        );
        let notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
        let mut before = if let Some(route) = &plan.before {
            route_rows(
                &self.routes.data,
                route,
                before_analysis,
                &self.routes.unknown_interfaces,
                notes.get(&route.key()).map(String::as_str).unwrap_or(""),
            )
        } else {
            let card = plan.card.as_ref();
            vec![
                (label("shell.routes.target"), "—".into()),
                (
                    label("shell.routes.adapter"),
                    card.map_or_else(
                        || format!("#{}", plan.interface.index),
                        |card| format!("{} · {}/{}", card.name, card.ip, card.prefix),
                    ),
                ),
                (label("shell.routes.gateway"), "—".into()),
                (
                    label("shell.routes.interfaceMetric"),
                    interface_mode_text(
                        Some(&plan.interface),
                        self.routes
                            .unknown_interfaces
                            .contains(&plan.interface.index),
                    ),
                ),
                (
                    label("shell.routes.preferredExit"),
                    preferred_summary(before_analysis),
                ),
            ]
        };
        before.push((
            label("shell.routes.defaultCount"),
            self.routes
                .data
                .rows
                .iter()
                .filter(|route| is_default(route))
                .count()
                .to_string(),
        ));
        if plan.before.is_some() {
            before.push((
                label("shell.routes.preferredExit"),
                preferred_summary(before_analysis),
            ));
        }
        let after_route = plan.after.as_ref().expect("form always has an after route");
        let mut after = route_rows(
            &preview.snapshot,
            after_route,
            &after_analysis,
            &preview.unknown,
            note.trim(),
        );
        after.push((
            label("shell.routes.defaultCount"),
            preview
                .snapshot
                .rows
                .iter()
                .filter(|route| is_default(route))
                .count()
                .to_string(),
        ));
        after.push((
            label("shell.routes.preferredExit"),
            preferred_summary(&after_analysis),
        ));
        let mut notes_out = Vec::new();
        if plan_changes(plan) {
            notes_out.push(label("shell.routes.risk"));
        }
        if plan.new_metric != Metric::Unchanged {
            let target_key = plan.after.as_ref().map(|route| route.key());
            notes_out.push(self.route_interface_impact(
                &preview.snapshot,
                plan.interface.index,
                target_key.as_deref(),
            ));
        }
        let preferred_before = preferred_summary(before_analysis);
        let preferred_after = preferred_summary(&after_analysis);
        if preferred_before != preferred_after {
            notes_out.push(tr!(
                "shell.routes.preferredChange",
                before = preferred_before,
                after = preferred_after
            ));
        }
        if plan_changes(plan) {
            notes_out.push(label("shell.routes.waitNote"));
        }
        Confirm {
            title: if plan.before.is_some() {
                label("shell.routes.confirmEditDefault")
            } else {
                label("shell.routes.confirmAddDefault")
            },
            before,
            after,
            note: notes_out.join(" "),
            danger: false,
            apply: label("shell.routes.apply"),
            plan: plan.clone(),
            note_value: Some(note.trim().to_string()),
            selected_before: self.routes.selected.clone(),
        }
    }

    fn route_delete_confirm(&self, plan: &Plan) -> Confirm {
        let route = plan.before.as_ref().expect("delete has a route");
        let preview = model::preview(&self.routes.data, &self.routes.unknown_interfaces, plan);
        let after_analysis = Analysis::compute(
            &preview.snapshot,
            &preview.unknown,
            self.routes.analysis.preferred.as_ref(),
        );
        let notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
        let mut before = route_rows(
            &self.routes.data,
            route,
            &self.routes.analysis,
            &self.routes.unknown_interfaces,
            notes.get(&route.key()).map(String::as_str).unwrap_or(""),
        );
        before.push((
            label("shell.routes.defaultCount"),
            self.routes
                .data
                .rows
                .iter()
                .filter(|item| is_default(item))
                .count()
                .to_string(),
        ));
        before.push((
            label("shell.routes.preferredExit"),
            preferred_summary(&self.routes.analysis),
        ));
        let mut after = vec![
            (
                label("shell.routes.target"),
                format!("{} ({})", label("shell.routes.deleted"), model::DESTINATION),
            ),
            (label("shell.routes.gateway"), route.gateway.to_string()),
            (
                label("shell.routes.defaultCount"),
                preview
                    .snapshot
                    .rows
                    .iter()
                    .filter(|item| is_default(item))
                    .count()
                    .to_string(),
            ),
            (
                label("shell.routes.preferredExit"),
                preferred_summary(&after_analysis),
            ),
            (
                label("shell.routes.remainingDefaults"),
                preview
                    .snapshot
                    .rows
                    .iter()
                    .filter(|item| is_default(item))
                    .map(|item| format!("{} · {}", item.alias, item.gateway))
                    .collect::<Vec<_>>()
                    .join("; "),
            ),
        ];
        if after[4].1.is_empty() {
            after[4].1 = label("shell.routes.none");
        }
        let mut text = format!(
            "{} {}",
            label("shell.routes.risk"),
            label("shell.routes.waitNote")
        );
        let before_preferred = preferred_summary(&self.routes.analysis);
        let after_preferred = preferred_summary(&after_analysis);
        if before_preferred != after_preferred {
            text.push(' ');
            text.push_str(&tr!(
                "shell.routes.preferredChange",
                before = before_preferred,
                after = after_preferred
            ));
        }
        Confirm {
            title: label("shell.routes.confirmDeleteDefault"),
            before,
            after,
            note: text,
            danger: true,
            apply: label("shell.routes.deleteDefault"),
            plan: plan.clone(),
            note_value: None,
            selected_before: self.routes.selected.clone(),
        }
    }

    fn route_preferred_confirm(&self, plan: &Plan) -> Confirm {
        let route = plan.before.as_ref().expect("preferred has a route");
        let preview = model::preview(&self.routes.data, &self.routes.unknown_interfaces, plan);
        let after_analysis = Analysis::compute(
            &preview.snapshot,
            &preview.unknown,
            self.routes.analysis.preferred.as_ref(),
        );
        let notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
        let route_key = route.key();
        let note = notes.get(&route_key).map(String::as_str).unwrap_or("");
        let mut before = route_rows(
            &self.routes.data,
            route,
            &self.routes.analysis,
            &self.routes.unknown_interfaces,
            note,
        );
        before.push((
            label("shell.routes.preferredExit"),
            preferred_summary(&self.routes.analysis),
        ));
        let after_route = plan.after.as_ref();
        let mut after = after_route
            .map(|route| {
                route_rows(
                    &preview.snapshot,
                    route,
                    &after_analysis,
                    &preview.unknown,
                    note,
                )
            })
            .unwrap_or_default();
        after.push((
            label("shell.routes.preferredExit"),
            preferred_summary(&after_analysis),
        ));
        let mut message = vec![
            if plan.new_metric == Metric::Unchanged {
                label("shell.routes.preferredNoMetricChange")
            } else {
                label("shell.routes.preferredMetricChange")
            },
            self.route_interface_impact(
                &preview.snapshot,
                plan.interface.index,
                Some(route_key.as_str()),
            ),
            label("shell.routes.waitNote"),
        ];
        if plan.new_metric == Metric::Unchanged {
            message.remove(1);
        }
        Confirm {
            title: label("shell.routes.confirmPreferred"),
            before,
            after,
            note: message.join(" "),
            danger: false,
            apply: label("shell.routes.setPreferredAction"),
            plan: plan.clone(),
            note_value: None,
            selected_before: self.routes.selected.clone(),
        }
    }

    fn route_metric_confirm(&self, plan: &Plan, restore: bool) -> Confirm {
        let route = plan.before.as_ref().expect("metric change has a route");
        let preview = model::preview(&self.routes.data, &self.routes.unknown_interfaces, plan);
        let after_analysis = Analysis::compute(
            &preview.snapshot,
            &preview.unknown,
            self.routes.analysis.preferred.as_ref(),
        );
        let notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
        let route_key = route.key();
        let note = notes.get(&route_key).map(String::as_str).unwrap_or("");
        let mut before = route_rows(
            &self.routes.data,
            route,
            &self.routes.analysis,
            &self.routes.unknown_interfaces,
            note,
        );
        before.push((
            label("shell.routes.preferredExit"),
            preferred_summary(&self.routes.analysis),
        ));
        let mut after = plan
            .after
            .as_ref()
            .map(|route| {
                route_rows(
                    &preview.snapshot,
                    route,
                    &after_analysis,
                    &preview.unknown,
                    note,
                )
            })
            .unwrap_or_default();
        after.push((
            label("shell.routes.preferredExit"),
            preferred_summary(&after_analysis),
        ));
        let mut message = vec![
            label("shell.routes.metricOnlyRoute"),
            self.route_interface_impact(
                &preview.snapshot,
                plan.interface.index,
                Some(route_key.as_str()),
            ),
        ];
        if restore && plan.new_metric == Metric::Auto && !plan.interface.automatic {
            message.push(label("shell.routes.restoreUnknown"));
        }
        let before_preferred = preferred_summary(&self.routes.analysis);
        let after_preferred = preferred_summary(&after_analysis);
        if before_preferred != after_preferred {
            message.push(tr!(
                "shell.routes.preferredChange",
                before = before_preferred,
                after = after_preferred
            ));
        }
        message.push(label("shell.routes.waitNote"));
        Confirm {
            title: if restore {
                label("shell.routes.confirmRestoreAuto")
            } else {
                label("shell.routes.confirmAdjustMetric")
            },
            before,
            after,
            note: message.join(" "),
            danger: false,
            apply: if restore {
                label("shell.routes.restoreAction")
            } else {
                label("shell.routes.applyAndCheck")
            },
            plan: plan.clone(),
            note_value: None,
            selected_before: self.routes.selected.clone(),
        }
    }

    fn route_interface_impact(
        &self,
        snapshot: &Snapshot,
        index: u32,
        exclude: Option<&str>,
    ) -> String {
        let names = snapshot
            .rows
            .iter()
            .filter(|route| route.index == index && exclude != Some(route.key().as_str()))
            .map(|route| {
                if is_default(route) {
                    format!("{} · {}", model::DESTINATION, route.gateway)
                } else {
                    route.dest.clone()
                }
            })
            .collect::<Vec<_>>();
        if names.is_empty() {
            label("shell.routes.interfaceImpact")
        } else {
            tr!(
                "shell.routes.interfaceImpactNamed",
                routes = names.join(", ")
            )
        }
    }

    fn route_commit(
        &mut self,
        plan: Plan,
        note_value: Option<String>,
        selected_before: Option<Route>,
        cx: &mut Context<Self>,
    ) {
        if self.routes.busy || self.routes.writing || self.routes.pending.is_some() {
            return;
        }
        if !plan_changes(&plan) {
            self.routes.close();
            self.routes.selected = plan
                .after
                .clone()
                .filter(|route| self.routes.data.rows.contains(route));
            self.route_apply_notes(&plan, note_value.as_deref());
            self.routes.status = "ok";
            cx.notify();
            return;
        }
        self.routes.begin_request(true);
        let request_id = self.routes.request_id;
        let before = self.routes.data.clone();
        let before_unknown = self.routes.unknown_interfaces.clone();
        let preview = model::preview(&before, &before_unknown, &plan);
        self.routes.close();
        let pending = Pending {
            backend: PendingBackend::Starting,
            connected: false,
            seconds: ROLLBACK_SECONDS,
            finishing: false,
            timed_out: false,
            plan: plan.clone(),
            note_value,
            before,
            before_unknown,
            after: preview.snapshot.clone(),
            after_unknown: preview.unknown.clone(),
            selected_before,
        };
        self.routes.pending = Some(pending);
        self.routes.selected = plan.after.clone();
        if self.options.test || self.options.fixture.is_some() {
            if let Some(pending) = &mut self.routes.pending {
                pending.backend = PendingBackend::Simulated;
                pending.connected = defaults::local_connected(&preview.snapshot);
            }
            self.routes.install_preview(preview);
            self.routes.busy = false;
            self.routes.writing = true;
            self.routes.status = "";
            self.route_start_countdown(request_id, cx);
            cx.notify();
            return;
        }
        cx.notify();
        let begin_plan = plan.clone();
        let task = cx.background_executor().spawn(async move {
            let started = defaults::begin(&begin_plan);
            let fresh = started.is_err().then(routes::read);
            (started, fresh)
        });
        cx.spawn(async move |this, cx| {
            let (started, fresh) = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.routes.request_id != request_id {
                    return;
                }
                match started {
                    Ok(guard) => {
                        let (after, after_unknown) = this
                            .routes
                            .pending
                            .as_ref()
                            .map(|pending| (pending.after.clone(), pending.after_unknown.clone()))
                            .unwrap_or_default();
                        let connected = guard.connected;
                        if let Some(pending) = &mut this.routes.pending {
                            pending.backend = PendingBackend::Live(guard);
                            pending.connected = connected;
                        }
                        this.routes.install_preview(Preview {
                            snapshot: after,
                            unknown: after_unknown,
                        });
                        this.routes.busy = false;
                        this.routes.writing = true;
                        this.routes.status = "";
                        this.route_start_countdown(request_id, cx);
                    }
                    Err(error) => {
                        let selected = this
                            .routes
                            .pending
                            .as_ref()
                            .and_then(|pending| pending.selected_before.clone());
                        this.routes.pending = None;
                        this.routes.busy = false;
                        this.routes.writing = false;
                        this.routes.selected = selected;
                        if let Some(Ok(snapshot)) = fresh {
                            this.routes.install_snapshot(snapshot);
                        }
                        this.routes.status = error;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn route_start_countdown(&mut self, request_id: u64, cx: &mut Context<Self>) {
        self.routes.countdown = None;
        let task = cx.spawn(async move |this, cx| {
            for _ in 0..ROLLBACK_SECONDS {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let keep = this
                    .update(cx, |this, cx| {
                        if this.routes.request_id != request_id {
                            return false;
                        }
                        let Some(pending) = &mut this.routes.pending else {
                            return false;
                        };
                        if pending.finishing || pending.seconds == 0 {
                            return false;
                        }
                        pending.seconds = pending.seconds.saturating_sub(1);
                        let expired = pending.seconds == 0;
                        if expired {
                            if let Some(task) = this.routes.countdown.take() {
                                task.detach();
                            }
                            this.route_finish_pending(false, true, cx);
                        }
                        cx.notify();
                        !expired
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        });
        self.routes.countdown = Some(task);
    }

    fn route_finish_pending(&mut self, keep: bool, timed_out: bool, cx: &mut Context<Self>) {
        let request_id = self.routes.request_id;
        let backend = {
            let Some(pending) = &mut self.routes.pending else {
                return;
            };
            if pending.finishing
                || !matches!(
                    &pending.backend,
                    PendingBackend::Live(_) | PendingBackend::Simulated
                )
            {
                return;
            }
            pending.finishing = true;
            pending.timed_out = timed_out;
            std::mem::replace(&mut pending.backend, PendingBackend::Finalizing)
        };
        self.routes.countdown = None;
        self.routes.busy = true;
        self.routes.writing = true;
        match backend {
            PendingBackend::Simulated => {
                let preview = self.routes.pending.as_ref().map(|pending| {
                    if keep {
                        Preview {
                            snapshot: pending.after.clone(),
                            unknown: pending.after_unknown.clone(),
                        }
                    } else {
                        Preview {
                            snapshot: pending.before.clone(),
                            unknown: pending.before_unknown.clone(),
                        }
                    }
                });
                self.route_complete_pending(request_id, keep, Ok(()), None, preview, cx);
            }
            PendingBackend::Live(guard) => {
                let task = cx.background_executor().spawn(async move {
                    let result = guard.finish(keep);
                    let fresh = routes::read();
                    (result, fresh)
                });
                cx.spawn(async move |this, cx| {
                    let (result, fresh) = task.await;
                    let _ = this.update(cx, |this, cx| {
                        let (read_error, preview) = match fresh {
                            Ok(snapshot) => (
                                None,
                                Some(Preview {
                                    snapshot,
                                    unknown: HashSet::new(),
                                }),
                            ),
                            Err(_) => (Some("readError"), None),
                        };
                        this.route_complete_pending(
                            request_id, keep, result, read_error, preview, cx,
                        );
                        cx.notify();
                    });
                })
                .detach();
            }
            PendingBackend::Starting | PendingBackend::Finalizing => {}
        }
    }

    fn route_complete_pending(
        &mut self,
        request_id: u64,
        keep: bool,
        result: Result<(), &'static str>,
        read_error: Option<&'static str>,
        preview: Option<Preview>,
        cx: &mut Context<Self>,
    ) {
        if self.routes.request_id != request_id {
            return;
        }
        let Some(pending) = self.routes.pending.take() else {
            return;
        };
        self.routes.busy = false;
        self.routes.writing = false;
        self.routes.countdown = None;
        if let Some(preview) = preview {
            self.routes.install_preview(preview);
        } else if matches!(result, Ok(())) {
            self.routes.install_preview(Preview {
                snapshot: if keep {
                    pending.after.clone()
                } else {
                    pending.before.clone()
                },
                unknown: if keep {
                    pending.after_unknown.clone()
                } else {
                    pending.before_unknown.clone()
                },
            });
        } else {
            self.routes.install_preview(Preview {
                snapshot: pending.before.clone(),
                unknown: pending.before_unknown.clone(),
            });
        }
        let applied = keep && result.is_ok();
        if applied {
            self.routes.selected = pending
                .plan
                .after
                .clone()
                .filter(|route| self.routes.data.rows.contains(route));
        } else {
            self.routes.selected = pending
                .selected_before
                .clone()
                .filter(|route| self.routes.data.rows.contains(route))
                .or_else(|| {
                    pending
                        .plan
                        .before
                        .clone()
                        .filter(|route| self.routes.data.rows.contains(route))
                });
        }
        if applied {
            self.route_apply_notes(&pending.plan, pending.note_value.as_deref());
        }
        let mut status = match (keep, result) {
            (true, Ok(())) => "ok",
            (true, Err(error)) => error,
            (false, Ok(())) if pending.timed_out => "timeout",
            (false, Ok(())) => "rolledBack",
            (false, Err(error)) => error,
        };
        if read_error.is_some() && matches!(status, "ok" | "rolledBack" | "timeout") {
            status = "readError";
        }
        self.routes.status = status;
        cx.notify();
    }

    fn route_apply_notes(&mut self, plan: &Plan, note_value: Option<&str>) {
        let mut notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
        let mut changed = false;
        if plan.before != plan.after
            && let Some(before) = &plan.before
        {
            changed |= notes.remove(&before.key()).is_some();
        }
        if let (Some(note), Some(after)) = (note_value, &plan.after) {
            let note = note.trim();
            if note.is_empty() {
                changed |= notes.remove(&after.key()).is_some();
            } else {
                notes.insert(after.key(), note.chars().take(60).collect());
                changed = true;
            }
        }
        if changed {
            self.prefs.set("routeNotes", notes);
        }
    }

    pub(super) fn route_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let ui = &self.routes;
        if self.nav.page != Page::Routes {
            return None;
        }
        if ui.standard.open() {
            return self.standard_overlay(cx);
        }
        if !ui.dialog_open() {
            return None;
        }
        let p = self.nav.palette;
        let title = |text: String| {
            div()
                .text_size(theme::font(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
        };
        let cancel = |id: &'static str, back: bool| {
            self.btn(id, label("shell.routes.cancel"), None, Plain)
                .flex_1()
                .on_click(cx.listener(move |this, _, window, cx| {
                    let has_form = this.routes.form.is_some() || this.routes.metric_form.is_some();
                    if back && has_form {
                        this.routes.confirm = None;
                    } else {
                        this.routes.close();
                        this.nav.focus.focus(window, cx);
                    }
                    cx.notify();
                }))
        };
        let mut box_ = div()
            .id("route-editor")
            .flex()
            .flex_col()
            .gap_3()
            .when(ui.form.is_some() && ui.confirm.is_none(), |d| d.gap_2())
            .p_5()
            .max_w(relative(0.95))
            .w(px(620.))
            .max_h(relative(0.94))
            .overflow_y_scroll()
            .bg(widgets::solid(p.flyout))
            .border_1()
            .border_color(p.stroke_strong)
            .rounded(px(8.))
            .shadow_lg()
            .text_color(p.ink)
            .text_size(theme::font(13.));
        if let Some(confirm) = &ui.confirm {
            box_ = box_.child(title(confirm.title.clone()));
            let card = |heading: &str, rows: &[(String, String)]| {
                let mut out = div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(p.stroke)
                    .bg(p.layer)
                    .child(
                        div()
                            .text_color(p.muted)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(heading.to_string()),
                    );
                for (label_text, value) in rows {
                    out = out.child(
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .text_size(theme::font(12.))
                            .child(
                                div()
                                    .w(px(94.))
                                    .flex_shrink_0()
                                    .text_color(p.muted)
                                    .child(label_text.clone()),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_normal()
                                    .child(value.clone()),
                            ),
                    );
                }
                out
            };
            box_ = box_
                .child(
                    div()
                        .flex()
                        .gap_3()
                        .child(card(&label("shell.routes.current"), &confirm.before))
                        .child(card(&label("shell.routes.changed"), &confirm.after)),
                )
                .when(!confirm.note.is_empty(), |d| {
                    d.child(
                        div()
                            .p_3()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(if confirm.danger {
                                p.danger.opacity(0.55)
                            } else {
                                p.stroke
                            })
                            .bg(if confirm.danger {
                                p.danger.opacity(0.08)
                            } else {
                                p.layer_strong
                            })
                            .text_color(if confirm.danger { p.danger } else { p.muted })
                            .whitespace_normal()
                            .child(confirm.note.clone()),
                    )
                })
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            self.btn(
                                "route-apply",
                                confirm.apply.clone(),
                                Some("CheckIcon"),
                                if confirm.danger { Danger } else { Accent },
                            )
                            .flex_1()
                            .on_click(cx.listener(|this, _, _, cx| {
                                let Some(confirm) = this.routes.confirm.take() else {
                                    return;
                                };
                                let check = if plan_changes(&confirm.plan) {
                                    defaults::check(&confirm.plan, &this.routes.data)
                                } else {
                                    Ok(())
                                };
                                if let Err(error) = check {
                                    this.routes.status = error;
                                    if let Some(form) = &mut this.routes.form {
                                        form.error = error;
                                    } else if let Some(form) = &mut this.routes.metric_form {
                                        form.error = error;
                                    } else {
                                        this.route_complete_stale(error);
                                    }
                                } else {
                                    this.route_commit(
                                        confirm.plan,
                                        confirm.note_value,
                                        confirm.selected_before,
                                        cx,
                                    );
                                }
                                cx.notify();
                            })),
                        )
                        .child(cancel("route-cancel", true)),
                );
        } else if let Some(form) = &ui.form {
            box_ = box_.child(title(if form.original.is_some() {
                label("shell.routes.editDefault")
            } else {
                label("shell.routes.addDefault")
            }));
            box_ = box_.child(
                div()
                    .text_color(p.muted)
                    .text_size(theme::font(12.))
                    .child(label("shell.routes.routeFormHint")),
            );
            box_ = box_.child(
                div()
                    .flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("shell.routes.target"))
                            .child(
                                div()
                                    .h(px(32.))
                                    .flex()
                                    .items_center()
                                    .px_3()
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(p.stroke)
                                    .bg(p.control_face)
                                    .font_family(theme::mono_font())
                                    .child("0.0.0.0/0"),
                            ),
                    )
                    .child(
                        div()
                            .w(px(150.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("shell.routes.mask"))
                            .child(
                                div()
                                    .h(px(32.))
                                    .flex()
                                    .items_center()
                                    .px_3()
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(p.stroke)
                                    .bg(p.control_face)
                                    .font_family(theme::mono_font())
                                    .child("0.0.0.0"),
                            ),
                    ),
            );
            box_ = box_.child(label("shell.routes.adapter"));
            let mut cards = div()
                .id("route-cards")
                .max_h(px(100.))
                .flex_shrink_0()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap(px(2.));
            if ui.data.cards.is_empty() {
                cards = cards.child(
                    div()
                        .p_2()
                        .text_color(p.danger)
                        .child(label("shell.routes.noAdapters")),
                );
            }
            for (row, card) in ui.data.cards.iter().enumerate() {
                let selected_card = card.clone();
                let selected = form.card.as_ref() == Some(card);
                let interface = ui.analysis.interface(card.index);
                cards = cards.child(
                    div()
                        .id(("route-card", row))
                        .flex()
                        .items_center()
                        .gap_2()
                        .min_h(px(32.))
                        .px_2()
                        .py_1()
                        .rounded(px(4.))
                        .hover(move |d| d.bg(p.hover))
                        .when(selected, |d| {
                            d.bg(p.control_checked)
                                .child(icon("CheckIcon", p.accent).size(px(14.)))
                        })
                        .child(div().flex_1().min_w_0().truncate().child(card_line(
                            card,
                            interface,
                            ui.unknown_interfaces.contains(&card.index),
                        )))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            let interface =
                                this.routes.analysis.interface(selected_card.index).cloned();
                            let mode =
                                interface
                                    .as_ref()
                                    .map_or(InterfaceMode::Manual, |interface| {
                                        if interface.automatic {
                                            InterfaceMode::Auto
                                        } else {
                                            InterfaceMode::Manual
                                        }
                                    });
                            let value = interface
                                .filter(|interface| {
                                    !interface.automatic
                                        && !this
                                            .routes
                                            .unknown_interfaces
                                            .contains(&interface.index)
                                })
                                .map(|interface| interface.metric.to_string())
                                .unwrap_or_default();
                            if let Some(form) = &mut this.routes.form {
                                form.card = Some(selected_card.clone());
                                form.interface_mode = mode;
                                form.error = "";
                                form.fields[2].update(cx, |field, cx| {
                                    field.set_value(value, window, cx);
                                });
                            }
                            cx.notify();
                        })),
                );
            }
            box_ = box_.child(cards);
            let field = |i: usize, label_text: String, hint: String| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap_2()
                            .child(label_text)
                            .when(!hint.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(theme::font(11.))
                                        .text_color(p.muted)
                                        .child(hint),
                                )
                            }),
                    )
                    .child(widgets::input(&form.fields[i]))
            };
            box_ = box_.child(
                div()
                    .flex()
                    .gap_3()
                    .child(field(
                        0,
                        label("shell.routes.gateway"),
                        tr!(
                            "shell.routes.charCount",
                            count = form.fields[0].read(cx).value().chars().count(),
                            max = 15
                        ),
                    ))
                    .child(div().w(px(130.)).child(field(
                        1,
                        label("shell.routes.routeMetricValue"),
                        "0–9999".into(),
                    ))),
            );
            let mut mode_row = div().flex().gap_1();
            for (mode, id, text) in [
                (
                    InterfaceMode::Auto,
                    "route-iface-auto",
                    label("shell.routes.automatic"),
                ),
                (
                    InterfaceMode::Manual,
                    "route-iface-manual",
                    label("shell.routes.manualMode"),
                ),
            ] {
                mode_row = mode_row.child(
                    self.tool_face(id, text, None, form.interface_mode == mode)
                        .flex_1()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(form) = &mut this.routes.form {
                                form.interface_mode = mode;
                                form.error = "";
                            }
                            cx.notify();
                        })),
                );
            }
            box_ = box_.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(label("shell.routes.interfaceMetric"))
                    .child(mode_row),
            );
            if form.interface_mode == InterfaceMode::Manual {
                box_ = box_.child(field(
                    2,
                    label("shell.routes.interfaceMetric"),
                    "1–9999".into(),
                ));
            } else {
                let interface = form
                    .card
                    .as_ref()
                    .and_then(|card| ui.analysis.interface(card.index));
                box_ = box_.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label("shell.routes.interfaceMetric"))
                        .child(
                            div()
                                .h(px(32.))
                                .flex()
                                .items_center()
                                .px_3()
                                .rounded(px(4.))
                                .border_1()
                                .border_color(p.stroke)
                                .bg(p.control_face)
                                .text_color(p.muted)
                                .child(interface_mode_text(
                                    interface,
                                    form.card.as_ref().is_some_and(|card| {
                                        ui.unknown_interfaces.contains(&card.index)
                                    }),
                                )),
                        ),
                );
            }
            let route_metric = parse_route_metric(&form.value(1, cx));
            let selected_interface = form
                .card
                .as_ref()
                .and_then(|card| ui.analysis.interface(card.index));
            let interface_value = match form.interface_mode {
                InterfaceMode::Auto => selected_interface.and_then(|interface| {
                    (!interface.automatic || ui.unknown_interfaces.contains(&interface.index))
                        .then_some(None)
                        .unwrap_or(Some(interface.metric))
                }),
                InterfaceMode::Manual => parse_manual_metric(&form.value(2, cx)),
            };
            let total = route_metric.zip(interface_value).map(|(a, b)| a + b);
            let system_decided = form.interface_mode == InterfaceMode::Auto
                && form.card.is_some()
                && selected_interface.is_some_and(|interface| {
                    !interface.automatic || ui.unknown_interfaces.contains(&interface.index)
                });
            let total_text = match total {
                Some(value) => value.to_string(),
                None if system_decided => label("shell.routes.systemDecided"),
                None => "—".into(),
            };
            box_ = box_.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(px(4.))
                    .bg(p.layer_strong)
                    .child(label("shell.routes.totalMetricValue"))
                    .child(
                        div()
                            .text_color(p.accent)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(total_text),
                    ),
            );
            box_ = box_.child(field(
                3,
                label("shell.routes.optional"),
                tr!(
                    "shell.routes.charCount",
                    count = form.fields[3].read(cx).value().chars().count(),
                    max = 60
                ),
            ));
            box_ = box_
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
                                .when(form.keep, |d| {
                                    d.bg(p.accent)
                                        .child(icon("CheckIcon", p.on_accent).size(px(14.)))
                                }),
                        )
                        .child(label("shell.routes.keep"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(form) = &mut this.routes.form {
                                form.keep = !form.keep;
                                form.error = "";
                                cx.notify();
                            }
                        })),
                )
                .when(!form.error.is_empty(), |d| {
                    d.child(
                        div()
                            .text_color(p.danger)
                            .whitespace_normal()
                            .child(notice(form.error)),
                    )
                })
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            self.btn(
                                "route-next",
                                label("shell.routes.next"),
                                Some("ArrowRightIcon"),
                                Accent,
                            )
                            .flex_1()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.route_form_next(cx);
                            })),
                        )
                        .child(cancel("route-cancel", false)),
                );
        } else if let Some(form) = &ui.metric_form {
            box_ = box_.child(title(label("shell.routes.adjustMetric")));
            box_ = box_.child(
                div()
                    .text_color(p.muted)
                    .text_size(theme::font(12.))
                    .child(label("shell.routes.metricOnlyRoute")),
            );
            box_ =
                box_.child(
                    div()
                        .p_3()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(p.stroke)
                        .bg(p.layer)
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(format!(
                            "0.0.0.0/0 · {} · {}",
                            form.route.alias, form.route.gateway
                        )))
                        .child(div().text_size(theme::font(12.)).text_color(p.muted).child(
                            format!(
                                "{} {} · {} {}",
                                label("shell.routes.routeMetricShort"),
                                form.route.metric,
                                label("shell.routes.interfaceMetric"),
                                interface_mode_text(
                                    ui.analysis.interface(form.route.index),
                                    ui.unknown_interfaces.contains(&form.route.index),
                                )
                            ),
                        )),
                );
            let mut mode_row = div().flex().gap_1();
            for (mode, id, text) in [
                (
                    InterfaceMode::Auto,
                    "route-metric-auto",
                    label("shell.routes.automatic"),
                ),
                (
                    InterfaceMode::Manual,
                    "route-metric-manual",
                    label("shell.routes.manualMode"),
                ),
            ] {
                mode_row = mode_row.child(
                    self.tool_face(id, text, None, form.mode == mode)
                        .flex_1()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(form) = &mut this.routes.metric_form {
                                form.mode = mode;
                                form.error = "";
                            }
                            cx.notify();
                        })),
                );
            }
            box_ = box_.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(label("shell.routes.interfaceMetric"))
                    .child(mode_row),
            );
            if form.mode == InterfaceMode::Manual {
                box_ = box_.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(label("shell.routes.interfaceMetric"))
                        .child(widgets::input(&form.fields[0])),
                );
            } else {
                box_ = box_.child(
                    div()
                        .h(px(32.))
                        .flex()
                        .items_center()
                        .px_3()
                        .rounded(px(4.))
                        .border_1()
                        .border_color(p.stroke)
                        .bg(p.control_face)
                        .text_color(p.muted)
                        .child(interface_mode_text(
                            ui.analysis.interface(form.route.index),
                            ui.unknown_interfaces.contains(&form.route.index),
                        )),
                );
            }
            let value = match form.mode {
                InterfaceMode::Auto => None,
                InterfaceMode::Manual => parse_manual_metric(&form.fields[0].read(cx).value()),
            };
            let total = value.map(|metric| u64::from(form.route.metric) + u64::from(metric));
            box_ = box_.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .rounded(px(4.))
                    .bg(p.layer_strong)
                    .child(label("shell.routes.totalMetricValue"))
                    .child(
                        div()
                            .text_color(p.accent)
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(match (form.mode, total) {
                                (_, Some(total)) => total.to_string(),
                                (InterfaceMode::Auto, None) => label("shell.routes.systemDecided"),
                                _ => "—".into(),
                            }),
                    ),
            );
            box_ = box_.child(
                div()
                    .text_size(theme::font(12.))
                    .text_color(p.muted)
                    .whitespace_normal()
                    .child(self.route_interface_impact(
                        &ui.data,
                        form.route.index,
                        Some(form.route.key().as_str()),
                    )),
            );
            box_ = box_
                .when(!form.error.is_empty(), |d| {
                    d.child(
                        div()
                            .text_color(p.danger)
                            .whitespace_normal()
                            .child(notice(form.error)),
                    )
                })
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            self.btn(
                                "route-metric-next",
                                label("shell.routes.applyAndCheck"),
                                Some("ArrowRightIcon"),
                                Accent,
                            )
                            .flex_1()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.route_metric_next(cx);
                            })),
                        )
                        .child(cancel("route-cancel", false)),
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

    fn route_complete_stale(&mut self, error: &'static str) {
        self.routes.status = error;
        self.routes.close();
    }
}

fn preferred_reason(error: &'static str) -> &'static str {
    match error {
        "notConnected" => "shell.routes.reasonDisconnected",
        "alreadyPreferred" => "shell.routes.reasonAlreadyPreferred",
        "sameNic" => "shell.routes.reasonSameNic",
        "cannotReach" => "shell.routes.reasonCannotReach",
        "metricUnknown" => "shell.routes.reasonUnknownMetric",
        "stale" => "shell.routes.reasonStale",
        _ => "shell.routes.reasonInvalid",
    }
}

fn example() -> Snapshot {
    let ethernet = label("shell.routes.ethernet");
    let cards = vec![
        Card {
            index: 7,
            ip: "192.0.2.8".parse().unwrap(),
            prefix: 24,
            name: ethernet.clone(),
        },
        Card {
            index: 8,
            ip: "198.51.100.66".parse().unwrap(),
            prefix: 24,
            name: label("shell.routes.wireless"),
        },
        Card {
            index: 9,
            ip: "203.0.113.45".parse().unwrap(),
            prefix: 24,
            name: format!("{ethernet} 2"),
        },
    ];
    let mut rows = Vec::new();
    for (dest, gateway, metric) in [
        ("198.51.100.5/32", "192.0.2.2", 1),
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
            alias: cards[0].name.clone(),
        });
    }
    for (card, gateway, metric) in [
        (&cards[0], "192.0.2.1", 0),
        (&cards[1], "198.51.100.1", 1),
        (&cards[2], "203.0.113.1", 10),
    ] {
        rows.push(Route {
            dest: model::DESTINATION.into(),
            gateway: gateway.parse().unwrap(),
            metric,
            index: card.index,
            manual: true,
            keep: true,
            alias: card.name.clone(),
        });
    }
    Snapshot {
        cards,
        rows,
        interfaces: vec![
            defaults::Interface {
                index: 7,
                metric: 50,
                automatic: false,
                connected: true,
            },
            defaults::Interface {
                index: 8,
                metric: 55,
                automatic: true,
                connected: false,
            },
            defaults::Interface {
                index: 9,
                metric: 10,
                automatic: false,
                connected: true,
            },
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::RoutePage;
    use crate::routes::{
        Card, Route,
        defaults::{Metric, Plan},
    };

    fn sample_confirm() -> super::Confirm {
        let route = super::example()
            .rows
            .into_iter()
            .find(|route| route.dest == "0.0.0.0/0")
            .unwrap();
        super::Confirm {
            title: String::new(),
            before: Vec::new(),
            after: Vec::new(),
            note: String::new(),
            danger: false,
            apply: String::new(),
            plan: Plan {
                before: Some(route),
                after: None,
                card: None,
                interface: super::defaults::Interface {
                    index: 7,
                    metric: 50,
                    automatic: false,
                    connected: true,
                },
                new_metric: Metric::Unchanged,
            },
            note_value: None,
            selected_before: None,
        }
    }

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
        page.confirm = Some(sample_confirm());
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

    #[test]
    fn route_fixture_has_interfaces_and_default_rows() {
        let snapshot = super::example();
        assert_eq!(snapshot.interfaces.len(), 3);
        assert_eq!(
            snapshot
                .rows
                .iter()
                .filter(|route| route.dest == "0.0.0.0/0")
                .count(),
            3
        );
        let route: &Route = snapshot
            .rows
            .iter()
            .find(|route| route.dest == "0.0.0.0/0")
            .unwrap();
        assert!(route.manual);
    }

    #[test]
    fn route_card_matches_longest_subnet_when_editing_a_default_route() {
        let mut snapshot = super::example();
        let broad = Card {
            index: 7,
            name: "Ethernet broad".into(),
            prefix: 16,
            ip: "10.20.0.10".parse().unwrap(),
        };
        let second = Card {
            index: 7,
            name: "Ethernet second".into(),
            prefix: 24,
            ip: "10.20.3.10".parse().unwrap(),
        };
        snapshot.cards.extend([broad, second.clone()]);
        let route = Route {
            dest: "0.0.0.0/0".into(),
            gateway: "10.20.3.1".parse().unwrap(),
            index: 7,
            metric: 5,
            keep: true,
            manual: true,
            alias: "Ethernet".into(),
        };
        assert_eq!(super::route_card(&snapshot, &route), Some(&second));
    }

    #[test]
    fn route_card_keeps_the_existing_display_for_an_unmatched_gateway() {
        let snapshot = super::example();
        let route = Route {
            dest: "0.0.0.0/0".into(),
            gateway: "172.16.0.1".parse().unwrap(),
            index: 7,
            metric: 5,
            keep: true,
            manual: true,
            alias: "Ethernet".into(),
        };
        let existing = snapshot.cards.iter().find(|card| card.index == 7).unwrap();
        assert_eq!(super::route_card(&snapshot, &route), Some(existing));
    }
}
