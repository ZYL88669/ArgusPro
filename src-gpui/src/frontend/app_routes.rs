//! Native app routing. Rules can be edited offline; the power switch is session-only.
use super::*;
mod picker;
use crate::app_routing::{self, Error, Rule, Worker};
use widgets::Tone::{Accent, Plain};

fn tr(key: &str) -> String {
    label(&format!("shell.appRouting.{key}"))
}
#[derive(Default)]
pub(super) struct Split {
    pub(super) tab: bool,
    pub(super) grouped: bool,
    pub(super) hide_disabled: bool,
    rules: Vec<Rule>,
    read: bool,
    draft: Option<Draft>,
    confirm: bool,
    requested: bool,
    pending: bool,
    error: Option<Error>,
    worker: Option<Worker>,
}
#[derive(Clone)]
struct Nic {
    id: String,
    name: String,
    ip: String,
}
struct Draft {
    pos: Option<usize>,
    item: Rule,
    path: Entity<InputState>,
    picker: Option<picker::Picker>,
    cards: Vec<Nic>,
    error: Option<&'static str>,
    delete: bool,
}
impl Split {
    pub(super) fn test_input(&self, key: &str) -> Option<Entity<InputState>> {
        self.draft
            .as_ref()
            .filter(|_| key == "routingExe")
            .map(|d| d.path.clone())
    }
    // Sort only the view. Toggles and editors keep the original rule index.
    fn visible_rules(&self) -> Vec<(usize, &Rule)> {
        let mut rows = self
            .rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| !self.hide_disabled || rule.enabled)
            .collect::<Vec<_>>();
        if self.grouped {
            rows.sort_by_key(|(_, rule)| &rule.adapter);
        }
        rows
    }

    pub(super) fn report(&self) -> serde_json::Value {
        serde_json::json!({"tab":self.tab,"grouped":self.grouped,"hideDisabled":self.hide_disabled,"visible":self.visible_rules().len(),"count":self.rules.len(),"enabled":self.rules.iter().filter(|r|r.enabled).count(),
           "loaded":self.worker.is_some(),"editor":self.draft.is_some(),"picker":self.draft.as_ref().is_some_and(|d|d.picker.is_some()),"programs":self.rules.iter().map(|r|r.paths().count()).sum::<usize>(),"error":self.draft.as_ref().and_then(|d|d.error)})
    }
    pub(super) fn dialog(&self) -> bool {
        self.draft.is_some() || self.confirm
    }
    pub(super) fn close(&mut self) {
        self.draft = None;
        self.confirm = false;
    }
    fn summary(&self) -> String {
        if self.pending {
            return tr("busy");
        }
        if let Some(err) = self.error {
            return tr(match err {
                Error::Admin => "admin",
                Error::Stopped => "stopped",
                Error::Invalid => "invalid",
                Error::Driver => "driver",
                Error::Integrity => "integrity",
                Error::Missing => "missing",
            });
        }
        tr(if self.worker.is_some() {
            "running"
        } else if self.requested {
            "idle"
        } else {
            "unloaded"
        })
    }
}
fn guid(id: &str) -> Option<String> {
    use windows::Win32::NetworkManagement::{
        IpHelper::ConvertInterfaceLuidToGuid, Ndis::NET_LUID_LH,
    };
    let luid = NET_LUID_LH {
        Value: id.parse().ok()?,
    };
    let mut g = windows::core::GUID::zeroed();
    // Both pointers are to stack values of exactly the Windows ABI types.
    unsafe {
        ConvertInterfaceLuidToGuid(&luid, &mut g).ok().ok()?;
    }
    Some(format!("{{{g:?}}}").to_ascii_uppercase())
}
impl Desktop {
    pub(super) fn split_init(&mut self) {
        if !self.split.read {
            self.split.read = true;
            self.split.rules = self.prefs.get("appRoutingRules", Vec::<Rule>::new());
        }
    }
    fn split_test(&self) -> bool {
        self.options.test || self.options.fixture.is_some()
    }
    fn split_cards(&self) -> Vec<Nic> {
        if self.split_test() {
            return vec![Nic {
                id: "{00112233-4455-6677-8899-AABBCCDDEEFF}".into(),
                name: label("shell.routes.ethernet"),
                ip: "192.0.2.8".into(),
            }];
        }
        self.snapshot
            .as_deref()
            .into_iter()
            .flat_map(|s| &s.hardware.nics)
            .filter_map(|n| {
                let info = &n.info;
                let ip = info.ipv4.first().or_else(|| info.ipv6.first())?;
                Some(Nic {
                    id: guid(&info.id)?,
                    name: info.name.to_string(),
                    ip: ip.to_string(),
                })
            })
            .collect()
    }
    fn split_save(&mut self, cx: &mut Context<Self>) {
        self.prefs.set("appRoutingRules", self.split.rules.clone());
        self.split_apply(cx);
    }
    fn split_apply(&mut self, cx: &mut Context<Self>) {
        if self.split.pending {
            return;
        }
        let active = self.split.requested && self.split.rules.iter().any(|r| r.enabled);
        let old = self.split.worker.take();
        self.split.error = None;
        if !active && old.is_none() {
            cx.notify();
            return;
        }
        if active && (self.split_test() || !self.held.info.elevated) {
            self.split.requested = false;
            if !self.split_test() {
                self.split.error = Some(Error::Admin);
            }
            cx.notify();
            return;
        }
        self.split.pending = true;
        let rules = self.split.rules.clone();
        let job = cx.background_executor().spawn(async move {
            if let Some(worker) = old {
                worker.stop()
            }
            if active {
                app_routing::start(&rules).map(Some)
            } else {
                Ok(None)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            let _ = this.update(cx, |this, cx| {
                this.split.pending = false;
                match result {
                    Ok(worker) => this.split.worker = worker,
                    Err(err) => {
                        this.split.requested = false;
                        this.split.error = Some(err)
                    }
                }
                cx.notify()
            });
        })
        .detach();
        cx.notify()
    }
    pub(super) fn split_health(&mut self, cx: &mut Context<Self>) {
        if self.split.worker.as_mut().is_some_and(|w| !w.running()) {
            self.split.worker = None;
            self.split.requested = false;
            self.split.error = Some(Error::Stopped);
            cx.notify()
        }
    }
    pub(super) fn split_edit(
        &mut self,
        pos: Option<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.split.pending || self.split.dialog() {
            return;
        }
        let mut cards = self.split_cards();
        let item = if let Some(index) = pos {
            let Some(existing) = self.split.rules.get(index) else {
                return;
            };
            if !cards.iter().any(|a| a.id == existing.adapter) {
                cards.insert(
                    0,
                    Nic {
                        id: existing.adapter.clone(),
                        name: existing.alias.clone(),
                        ip: tr("offline"),
                    },
                );
            }
            existing.clone()
        } else {
            Rule {
                enabled: true,
                children: true,
                adapter: cards.first().map(|a| a.id.clone()).unwrap_or_default(),
                alias: cards.first().map(|a| a.name.clone()).unwrap_or_default(),
                ..Default::default()
            }
        };
        let path = cx.new(|cx| {
            let mut state = InputState::new(w, cx);
            state.set_value(item.exe.clone(), w, cx);
            state
        });
        path.read(cx).focus_handle(cx).focus(w, cx);
        self.split.draft = Some(Draft {
            pos,
            item,
            path,
            picker: None,
            cards,
            error: None,
            delete: false,
        });
        if pos.is_none() {
            self.picker_open(w, cx);
        }
        cx.notify()
    }
    fn split_accept(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(f) = self.split.draft.as_mut() else {
            return;
        };
        let rules = &mut self.split.rules;
        if let Some(i) = f.pos.filter(|_| f.delete) {
            rules.remove(i);
        } else {
            let r = f.item.clone();
            if r.adapter.is_empty() || (rules.len() >= 128 && f.pos.is_none()) {
                f.error = Some("invalid");
                cx.notify();
                return;
            }
            if let Err(e) = r.validate(rules, f.pos) {
                f.error = Some(e);
                cx.notify();
                return;
            }
            if let Some(i) = f.pos {
                rules[i] = r
            } else {
                rules.push(r)
            }
        }
        self.split.close();
        self.nav.focus.focus(w, cx);
        self.split_save(cx);
        cx.notify()
    }
    pub(super) fn split_view(&mut self, w: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.split_init();
        let p = self.nav.palette;
        let cards = self.split_cards();
        let s = &self.split;
        let power = self.toggle(
            "routing-power",
            tr("apps"),
            s.requested,
            s.pending || self.split_test(),
            |this, on, _, cx| {
                if on {
                    this.split.confirm = true;
                    cx.notify()
                } else {
                    this.split.requested = on;
                    this.split_apply(cx)
                }
            },
            w,
            cx,
        );
        let info = if self.split_test() {
            tr("test")
        } else if s.error.is_some() {
            s.summary()
        } else if s.worker.is_some() {
            tr("on")
        } else if s.requested {
            tr("idle")
        } else {
            tr("off")
        };
        let header = div()
            .flex()
            .items_center()
            .gap_3()
            .rounded(px(8.))
            .border_1()
            .border_color(p.stroke)
            .bg(p.layer)
            .px_4()
            .py_3()
            .child(icon("NetworkIcon", p.ink).size(px(21.)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(tr("master"))
                    .child(
                        div()
                            .text_size(theme::font(12.))
                            .text_color(if s.error.is_some() { p.danger } else { p.muted })
                            .child(info),
                    ),
            )
            .child(power);
        let width = f32::from(w.viewport_size().width);
        let widths = if width < 830. {
            [0.35, 0.28, 0., 0., 0., 0., 0.17, 0.123, 0.077]
        } else if width < 1090. {
            [0.23, 0.19, 0.14, 0.14, 0., 0., 0.13, 0.10, 0.07]
        } else {
            [0.18, 0.16, 0.114, 0.115, 0.115, 0.12, 0.078, 0.066, 0.052]
        };
        let cell = |i: usize| {
            div()
                .flex_shrink_0()
                .w(relative(widths[i]))
                .min_w_0()
                .px_2()
                .overflow_hidden()
                .when(i >= 7, |d| d.flex().justify_center())
        };
        let mut head = div()
            .flex()
            .items_center()
            .h(px(38.))
            .flex_shrink_0()
            .border_b_1()
            .border_color(p.stroke)
            .text_color(p.muted);
        for (i, title) in [
            tr("path"),
            tr("adapter"),
            tr("protocol"),
            tr("family"),
            "DNS".to_owned(),
            tr("failure"),
            tr("status"),
            tr("enabled"),
            tr("change"),
        ]
        .into_iter()
        .enumerate()
        {
            if widths[i] > 0. {
                head = head.child(cell(i).child(div().truncate().child(title)))
            }
        }
        let mut body = div()
            .id("split-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let q = self.process.query.trim().to_lowercase();
        let mut shown = 0;
        let mut group = None;
        for (i, r) in s.visible_rules() {
            let card = cards.iter().find(|a| a.id == r.adapter);
            let alias = card.map_or(&r.alias, |a| &a.name);
            let addr = card.map_or_else(|| tr("offline"), |a| a.ip.clone());
            let (title, name) = picker::summary(r);
            if !q.is_empty()
                && !title.to_lowercase().contains(&q)
                && !r.targets.iter().any(|t| {
                    t.path.to_lowercase().contains(&q) || t.name.to_lowercase().contains(&q)
                })
                && ![&r.exe, alias, &addr]
                    .iter()
                    .any(|x| x.to_lowercase().contains(&q))
            {
                continue;
            }
            if s.grouped && group != Some(&r.adapter) {
                group = Some(&r.adapter);
                body = body.child(
                    div()
                        .px_2()
                        .py_1()
                        .text_color(p.muted)
                        .child(format!("{alias}  ·  {addr}")),
                );
            }
            shown += 1;
            let status = if !r.enabled {
                "disabled"
            } else if s.worker.is_none() {
                "pending"
            } else if card.is_none() {
                if r.fallback { "fallback" } else { "offline" }
            } else {
                "enabled"
            };
            let mut row = div()
                .id(("split-row", i))
                .flex()
                .items_center()
                .h(px(48.))
                .rounded(px(4.))
                .hover(move |d| d.bg(p.hover));
            let vals = [
                title,
                alias.to_owned(),
                match r.protocol {
                    1 => "TCP".into(),
                    2 => "UDP".into(),
                    _ => tr("both"),
                },
                match r.family {
                    1 => "IPv4".into(),
                    2 => "IPv6".into(),
                    _ => tr("dual"),
                },
                tr(if r.system_dns {
                    "systemDns"
                } else {
                    "followDns"
                }),
                tr(if r.fallback { "fallback" } else { "block" }),
                tr(status),
            ];
            for (j, v) in vals.into_iter().enumerate() {
                if widths[j] == 0. {
                    continue;
                }
                let mut content = cell(j).id(("split-cell", i * 10 + j)).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, w, cx| {
                        if e.click_count == 2 {
                            this.split_edit(Some(i), w, cx)
                        }
                    }),
                );
                if j == 0 || j == 1 {
                    let bottom = if j == 0 { name.clone() } else { addr.clone() };
                    content = content
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(j == 0, |d| d.child(icon("AppsIcon", p.muted).size(px(17.))))
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .child(div().truncate().child(v))
                                .child(
                                    div()
                                        .truncate()
                                        .text_color(p.muted)
                                        .text_size(theme::font(11.))
                                        .child(bottom),
                                ),
                        );
                } else {
                    content = content.child(
                        div()
                            .truncate()
                            .when(j == 6 && status != "enabled", |d| d.text_color(p.muted))
                            .child(v),
                    );
                }
                row = row.child(content)
            }
            row = row
                .child(cell(7).child(self.toggle(
                    format!("rule-on-{i}"),
                    name,
                    r.enabled,
                    s.pending,
                    move |this, on, _, cx| {
                        if this.split.pending {
                            return;
                        }
                        if let Some(rule) = this.split.rules.get_mut(i) {
                            rule.enabled = on;
                            this.split_save(cx)
                        }
                    },
                    w,
                    cx,
                )))
                .child(
                    cell(8).child(
                        self.btn(format!("rule-edit-{i}"), "", Some("SettingsIcon"), Plain)
                            .on_click(
                                cx.listener(move |this, _, w, cx| this.split_edit(Some(i), w, cx)),
                            ),
                    ),
                );
            body = body.child(row)
        }
        if shown == 0 {
            let empty =
                if s.hide_disabled && !s.rules.is_empty() && !s.rules.iter().any(|r| r.enabled) {
                    "allHidden"
                } else {
                    "none"
                };
            body = body.child(div().p_5().text_color(p.muted).child(tr(empty)))
        }
        let footer = div()
            .border_t_1()
            .border_color(p.stroke)
            .px_3()
            .py_2()
            .flex()
            .justify_between()
            .gap_2()
            .text_size(theme::font(12.))
            .text_color(p.muted)
            .child(s.summary())
            .child(div().truncate().child(tr("hint")));
        div()
            .mx(px(12.))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(theme::font(13.))
            .text_color(p.ink)
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .bg(p.layer)
                    .border_1()
                    .border_color(p.stroke)
                    .rounded(px(8.))
                    .overflow_hidden()
                    .child(head)
                    .child(body)
                    .child(footer),
            )
            .into_any_element()
    }

    pub(super) fn split_overlay(
        &self,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.nav.page != Page::Routes || !self.split.dialog() {
            return None;
        }
        let p = self.nav.palette;
        let mut sheet = div()
            .id("split-editor")
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .max_w(relative(0.95))
            .w(px(474.))
            .max_h(relative(0.94))
            .overflow_y_scroll()
            .bg(widgets::solid(p.flyout))
            .border_1()
            .border_color(p.stroke_strong)
            .rounded(px(8.))
            .shadow_lg()
            .text_color(p.ink)
            .text_size(theme::font(13.));
        let title = |s: String| {
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(theme::font(20.))
                .child(s)
        };
        let caption = |s: String| {
            div()
                .text_size(theme::font(12.))
                .text_color(p.muted)
                .child(s)
        };
        if let Some(f) = &self.split.draft
            && let Some(picker) = &f.picker
        {
            return Some(
                div()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(black().opacity(0.32))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(sheet.w(px(558.)).child(self.picker_body(f, picker, w, cx)))
                    .into_any_element(),
            );
        }
        let mut actions = div().flex().gap_2();
        let mut submit = tr("save");
        if self.split.confirm {
            sheet = sheet
                .child(title(tr("apps")))
                .child(tr("confirm"))
                .child(caption(tr("notice")));
            submit = label("shell.routes.apply")
        } else if let Some(f) = self.split.draft.as_ref() {
            if f.delete {
                sheet = sheet.child(title(tr("remove"))).child(f.item.exe.clone());
                submit = label("shell.routes.delete")
            } else {
                let r = &f.item;
                sheet = sheet
                    .child(title(tr(if f.pos.is_some() { "edit" } else { "add" })))
                    .child(tr("path"))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon("AppsIcon", p.muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().child(picker::summary(r).0))
                                    .child(div().truncate().text_color(p.muted).child(
                                        if r.targets.len() <= 1 {
                                            r.exe.clone()
                                        } else {
                                            picker::summary(r).1
                                        },
                                    )),
                            )
                            .child(
                                self.btn("split-browse", tr("change"), None, Plain)
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.picker_open(w, cx)),
                                    ),
                            ),
                    );
                let nic = f.cards.iter().position(|a| a.id == r.adapter);
                let fields = [
                    (
                        tr("adapter"),
                        f.cards
                            .iter()
                            .map(|a| format!("{}  ·  {}", a.name, a.ip))
                            .collect::<Vec<_>>(),
                        nic,
                    ),
                    (
                        tr("protocol"),
                        vec![tr("both"), "TCP".into(), "UDP".into()],
                        Some(r.protocol),
                    ),
                    (
                        tr("family"),
                        vec![tr("dual"), "IPv4".into(), "IPv6".into()],
                        Some(r.family),
                    ),
                    (
                        "DNS".into(),
                        vec![tr("followDns"), tr("systemDns")],
                        Some(r.system_dns as usize),
                    ),
                    (
                        tr("failure"),
                        vec![tr("block"), tr("fallback")],
                        Some(r.fallback as usize),
                    ),
                ];
                let mut line = div().flex().gap_2();
                for (k, (name, options, choice)) in fields.into_iter().enumerate() {
                    let empty = options.is_empty();
                    let select = self.select(
                        format!("split-field-{k}"),
                        name.clone(),
                        options,
                        choice,
                        empty,
                        move |this, n, _, cx| {
                            if let Some(d) = &mut this.split.draft {
                                d.error = None;
                                match k {
                                    0 => {
                                        if let Some(a) = d.cards.get(n) {
                                            d.item.adapter = a.id.clone();
                                            d.item.alias = a.name.clone()
                                        }
                                    }
                                    1 => d.item.protocol = n,
                                    2 => d.item.family = n,
                                    3 => d.item.system_dns = n == 1,
                                    _ => d.item.fallback = n == 1,
                                }
                                cx.notify()
                            }
                        },
                        cx,
                    );
                    line = line.child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(name)
                            .child(select),
                    );
                    if k % 2 == 0 {
                        sheet = sheet.child(line);
                        line = div().flex().gap_2()
                    }
                }
                if r.fallback {
                    sheet = sheet.child(div().text_color(p.danger).child(tr("risk")))
                }
                if !r.system_dns {
                    sheet = sheet.child(caption(tr("notice")))
                }
                for (id, key, value) in [
                    ("split-child", "children", r.children),
                    ("split-enabled", "enable", r.enabled),
                ] {
                    sheet = sheet.child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(self.toggle(
                                id,
                                tr(key),
                                value,
                                false,
                                move |this, v, _, cx| {
                                    if let Some(d) = &mut this.split.draft {
                                        if key == "children" {
                                            d.item.children = v
                                        } else {
                                            d.item.enabled = v
                                        }
                                        cx.notify()
                                    }
                                },
                                w,
                                cx,
                            ))
                            .child(tr(key)),
                    );
                }
                if let Some(e) = f.error {
                    sheet = sheet.child(div().text_color(p.danger).child(tr(e)))
                }
                if f.pos.is_some() {
                    actions = actions.child(
                        self.btn("split-delete", "", Some("TrashIcon"), Plain)
                            .accessibility_label(label("shell.routes.delete"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(f) = &mut this.split.draft {
                                    f.delete = true;
                                    cx.notify()
                                }
                            })),
                    );
                }
            }
        }
        actions = actions
            .child(
                self.btn("split-submit", submit, None, Accent)
                    .flex_1()
                    .on_click(cx.listener(|this, _, w, cx| {
                        if this.split.confirm {
                            this.split.confirm = false;
                            this.split.requested = true;
                            this.split_apply(cx)
                        } else {
                            this.split_accept(w, cx)
                        }
                    })),
            )
            .child(
                self.btn("split-cancel", label("shell.routes.cancel"), None, Plain)
                    .flex_1()
                    .on_click(cx.listener(|this, _, w, cx| this.split_cancel(w, cx))),
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .bg(black().opacity(0.32))
                .flex()
                .items_center()
                .justify_center()
                .child(sheet.child(actions))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod toolbar_tests {
    use super::{Rule, Split};

    #[test]
    fn grouping_and_hiding_never_retarget_or_reorder_rules() {
        let mut split = Split {
            rules: [("b", true), ("a", false), ("b", true), ("a", true)]
                .into_iter()
                .map(|(id, enabled)| Rule {
                    adapter: id.into(),
                    enabled,
                    ..Rule::default()
                })
                .collect(),
            ..Split::default()
        };
        let indices = |s: &Split| {
            s.visible_rules()
                .into_iter()
                .map(|(i, _)| i)
                .collect::<Vec<_>>()
        };
        split.grouped = true;
        assert_eq!(indices(&split), [1, 3, 0, 2]);
        split.hide_disabled = true;
        assert_eq!(indices(&split), [3, 0, 2]);
        split.grouped = false;
        assert_eq!(indices(&split), [0, 2, 3]);
        split.hide_disabled = false;
        assert_eq!(indices(&split), [0, 1, 2, 3]);
        assert!(!split.requested && split.worker.is_none());
    }
}
