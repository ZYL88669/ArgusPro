use super::*;
use crate::routes::Change;
use widgets::Tone::{Accent, Plain};

#[derive(Default)]
pub(super) struct Editor {
    form: Option<Form>,
    confirm: Option<Change>,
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

impl Editor {
    pub(super) fn open(&self) -> bool {
        self.form.is_some() || self.confirm.is_some()
    }

    pub(super) fn close(&mut self) {
        self.form = None;
        self.confirm = None;
    }

    pub(super) fn editor(&self) -> Option<&'static str> {
        self.form.as_ref().map(|form| {
            if form.original.is_some() {
                "edit"
            } else {
                "add"
            }
        })
    }

    pub(super) fn deleting(&self) -> bool {
        self.confirm
            .as_ref()
            .is_some_and(|change| change.after.is_none())
    }
}

impl Form {
    fn value(&self, index: usize, cx: &App) -> String {
        self.fields[index].read(cx).value().trim().to_string()
    }

    fn target(&self, cx: &App) -> Option<(std::net::Ipv4Addr, u8)> {
        let value = self.value(0, cx);
        if value.contains('/') {
            return routes::parse(&value);
        }
        let prefix = if self.subnet {
            self.value(1, cx)
                .parse::<u8>()
                .ok()
                .filter(|prefix| (1..32).contains(prefix))?
        } else {
            32
        };
        Some((value.parse().ok()?, prefix))
    }

    fn request(&self, snapshot: &Snapshot, cx: &App) -> Result<Change, &'static str> {
        let (address, prefix) = self.target(cx).ok_or("invalid")?;
        let card = snapshot.cards.get(self.card).ok_or("adapter")?.clone();
        let row = Route {
            dest: format!("{}/{prefix}", routes::network(address, prefix)),
            gateway: self.value(2, cx).parse().map_err(|_| "invalid")?,
            index: card.index,
            alias: card.name.clone(),
            metric: self.value(3, cx).parse().map_err(|_| "invalid")?,
            manual: true,
            keep: self.keep,
        };
        let change = Change::new(self.original.clone(), Some(row), Some(card));
        change.check(snapshot)?;
        Ok(change)
    }
}

impl Desktop {
    pub(super) fn standard_key(
        &mut self,
        key: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.routes.standard.open() {
            return false;
        }
        if key == "escape" {
            if self.routes.standard.confirm.take().is_none() || self.routes.standard.form.is_none()
            {
                self.routes.close();
                self.nav.focus.focus(window, cx);
            }
            cx.notify();
            return true;
        }
        self.routes.standard.confirm.is_some()
    }

    pub(super) fn standard_action(
        &mut self,
        action: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.nav.page != Page::Routes
            || self.split.dialog()
            || self.routes.dialog_open()
            || self.routes.writing
        {
            return;
        }
        let selected = self.routes.selected.clone();
        match action {
            1 => self.standard_edit(None, window, cx),
            2 | 3 => {
                if let Some(old) = selected.filter(|route| {
                    self.routes.data.editable(route) && self.routes.data.rows.contains(route)
                }) {
                    if action == 2 {
                        self.standard_edit(Some(old), window, cx);
                    } else {
                        self.routes.standard.confirm = Some(Change::new(Some(old), None, None));
                    }
                } else if self.routes.loaded {
                    self.routes.status = "stale";
                }
            }
            _ => return,
        }
        cx.notify();
    }

    pub(super) fn standard_overlay(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let ui = &self.routes;
        if self.nav.page != Page::Routes || !ui.standard.open() {
            return None;
        }
        let palette = self.nav.palette;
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
            .bg(widgets::solid(palette.flyout))
            .border_1()
            .border_color(palette.stroke_strong)
            .rounded(px(8.))
            .shadow_lg()
            .text_color(palette.ink)
            .text_size(theme::font(13.));
        let title = |text: String| {
            div()
                .text_size(theme::font(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(text)
        };
        let button = |id: &'static str, text: String, tone| self.btn(id, text, None, tone).flex_1();
        let cancel = button("route-cancel", label("shell.routes.cancel"), Plain).on_click(
            cx.listener(|this, _, window, cx| {
                if this.routes.standard.confirm.take().is_none()
                    || this.routes.standard.form.is_none()
                {
                    this.routes.close();
                    this.nav.focus.focus(window, cx);
                }
                cx.notify();
            }),
        );
        if let Some(change) = &ui.standard.confirm {
            let deleting = change.after.is_none();
            let editing = change.before.is_some();
            box_ = box_.child(title(if deleting {
                label("shell.routes.confirmDelete")
            } else if editing {
                label("shell.routes.confirmEdit")
            } else {
                label("shell.routes.confirmAdd")
            }));
            for (caption, route) in [
                (label("shell.routes.current"), &change.before),
                (label("shell.routes.changed"), &change.after),
            ] {
                if let Some(route) = route {
                    box_ = box_
                        .child(div().text_color(palette.muted).child(format!(
                            "{}  ·  {} {}  ·  {}",
                            caption,
                            label("shell.routes.metric"),
                            route.metric,
                            if route.keep {
                                label("shell.routes.permanent")
                            } else {
                                label("shell.routes.temporary")
                            }
                        )))
                        .child(route.description());
                }
            }
            if change
                .after
                .as_ref()
                .is_some_and(|route| ui.data.overlaps(route, change.before.as_ref()))
            {
                box_ = box_.child(
                    div()
                        .text_color(palette.danger)
                        .child(label("shell.routes.overlap")),
                );
            }
            box_ = box_
                .child(
                    div()
                        .text_color(palette.muted)
                        .child(label("shell.routes.risk")),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button(
                                "route-apply",
                                if deleting {
                                    label("shell.routes.delete")
                                } else {
                                    label("shell.routes.apply")
                                },
                                Accent,
                            )
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    if let Some(change) = this.routes.standard.confirm.take() {
                                        if change.check(&this.routes.data).is_ok() {
                                            this.standard_request(Some(change), cx);
                                        } else {
                                            this.routes.status = "stale";
                                            this.routes.close();
                                        }
                                        this.nav.focus.focus(window, cx);
                                        cx.notify();
                                    }
                                },
                            )),
                        )
                        .child(cancel),
                );
        } else if let Some(form) = &ui.standard.form {
            let field = |index: usize, text: String| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .flex_1()
                    .min_w_0()
                    .child(text)
                    .child(widgets::input(&form.fields[index]))
            };
            box_ = box_.child(title(if form.original.is_some() {
                label("shell.routes.edit")
            } else {
                label("shell.routes.add")
            }));
            let mut mode = div().flex().gap_1();
            for (subnet, id, text) in [
                (false, "route-one", label("shell.routes.single")),
                (true, "route-subnet", label("shell.routes.subnet")),
            ] {
                mode = mode.child(
                    self.tool_face(id, text, None, subnet == form.subnet)
                        .flex_1()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            if let Some(form) = &mut this.routes.standard.form {
                                if let Some((address, prefix)) = form.target(cx) {
                                    form.fields[0].update(cx, |state, cx| {
                                        state.set_value(address.to_string(), window, cx);
                                    });
                                    if prefix < 32 {
                                        form.fields[1].update(cx, |state, cx| {
                                            state.set_value(prefix.to_string(), window, cx);
                                        });
                                    }
                                }
                                form.subnet = subnet;
                                form.error = "";
                                cx.notify();
                            }
                        })),
                );
            }
            box_ = box_.child(mode).child(
                div()
                    .flex()
                    .gap_3()
                    .child(field(0, label("shell.routes.target")))
                    .when(form.subnet, |panel| {
                        panel.child(
                            div()
                                .w(px(100.))
                                .child(field(1, label("shell.routes.prefix"))),
                        )
                    }),
            );
            if let Some((address, prefix)) = form.target(cx) {
                let range = if prefix < 32 {
                    format!(
                        "{} – {}   ·   {} {}",
                        routes::network(address, prefix),
                        routes::end(address, prefix),
                        1u64 << (32 - prefix),
                        label("shell.routes.addresses")
                    )
                } else {
                    format!("{address}/32")
                };
                box_ = box_.child(
                    div()
                        .text_size(theme::font(12.))
                        .text_color(palette.muted)
                        .child(format!(
                            "{} {}   ·   {}",
                            label("shell.routes.netmask"),
                            routes::mask(prefix),
                            range
                        )),
                );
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
            for (index, card) in ui.data.cards.iter().enumerate() {
                cards = cards.child(
                    div()
                        .id(("route-card", index))
                        .flex()
                        .gap_2()
                        .items_center()
                        .h(px(32.))
                        .px_2()
                        .rounded(px(4.))
                        .hover(move |style| style.bg(palette.hover))
                        .when(form.card == index, |div| {
                            div.bg(palette.accent.opacity(0.14))
                                .child(icon("CheckIcon", palette.accent).size(px(14.)))
                        })
                        .child(format!(
                            "{}   ·   {}/{}   ·   #{}",
                            card.name, card.ip, card.prefix, card.index
                        ))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(form) = &mut this.routes.standard.form {
                                form.card = index;
                                form.error = "";
                                cx.notify();
                            }
                        })),
                );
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
                                .border_color(palette.stroke_strong)
                                .rounded(px(3.))
                                .when(form.keep, |div| {
                                    div.bg(palette.accent)
                                        .child(icon("CheckIcon", palette.on_accent).size(px(14.)))
                                }),
                        )
                        .child(label("shell.routes.keep"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(form) = &mut this.routes.standard.form {
                                form.keep = !form.keep;
                                cx.notify();
                            }
                        })),
                )
                .when(!form.error.is_empty(), |panel| {
                    panel.child(div().text_color(palette.danger).child(notice(form.error)))
                })
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button("route-next", label("shell.routes.next"), Accent).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.standard_next(cx);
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

    fn standard_edit(&mut self, old: Option<Route>, window: &mut Window, cx: &mut Context<Self>) {
        if self.routes.writing
            || !self.routes.loaded
            || old.as_ref().is_some_and(|route| {
                !self.routes.data.editable(route) || !self.routes.data.rows.contains(route)
            })
        {
            return;
        }
        let notes: HashMap<String, String> = self.prefs.get("routeNotes", HashMap::new());
        let mut values = [
            String::new(),
            "24".into(),
            String::new(),
            "1".into(),
            String::new(),
        ];
        let mut keep = true;
        let mut subnet = false;
        let mut card = 0;
        if let Some(route) = &old {
            let Some((address, prefix)) = routes::parse(&route.dest) else {
                return;
            };
            values[0] = address.to_string();
            subnet = prefix < 32;
            if subnet {
                values[1] = prefix.to_string();
            }
            values[2] = route.gateway.to_string();
            values[3] = route.metric.to_string();
            values[4] = notes.get(&route.key()).cloned().unwrap_or_default();
            keep = route.keep;
            card = self
                .routes
                .data
                .cards
                .iter()
                .position(|candidate| {
                    candidate.index == route.index
                        && routes::network(candidate.ip, candidate.prefix)
                            == routes::network(route.gateway, candidate.prefix)
                })
                .unwrap_or(self.routes.data.cards.len());
        }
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
                                if let Some(form) = &mut this.routes.standard.form {
                                    form.error = "";
                                }
                                cx.notify();
                            }
                            InputEvent::PressEnter { .. } => {
                                this.standard_next(cx);
                                window.refresh();
                            }
                            _ => {}
                        }),
                    );
                    field
                })
                .collect::<Vec<_>>();
        fields[0].read(cx).focus_handle(cx).focus(window, cx);
        self.routes.standard.form = Some(Form {
            original: old,
            fields,
            card,
            keep,
            subnet,
            error: "",
            _watch: watch,
        });
        cx.notify();
    }

    fn standard_next(&mut self, cx: &mut Context<Self>) {
        let result = self
            .routes
            .standard
            .form
            .as_ref()
            .map(|form| form.request(&self.routes.data, cx));
        match result {
            Some(Ok(change)) => self.routes.standard.confirm = Some(change),
            Some(Err(error)) => {
                if let Some(form) = &mut self.routes.standard.form {
                    form.error = error;
                }
            }
            None => return,
        }
        cx.notify();
    }

    fn standard_request(&mut self, change: Option<Change>, cx: &mut Context<Self>) {
        if self.routes.writing
            || (self.routes.busy && change.is_none())
            || self.routes.pending.is_some()
        {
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
            .standard
            .form
            .as_ref()
            .map(|form| form.value(4, cx))
            .unwrap_or_default();
        self.routes.begin_request(change.is_some());
        let request_id = self.routes.request_id;
        self.routes.close();
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let result = if let Some(change) = &change {
                if change.before == change.after {
                    Ok(())
                } else {
                    routes::elevate(change)
                }
            } else {
                Ok(())
            };
            (result, routes::read(), change)
        });
        cx.spawn(async move |this, cx| {
            let (result, fresh, change) = task.await;
            let _ = this.update(cx, |this, cx| {
                if !this.routes.finish_request(request_id) {
                    return;
                }
                this.routes.status = "";
                match fresh {
                    Err(error) => {
                        this.routes.status = error;
                        this.routes.selected = None;
                        this.routes.loaded = false;
                        this.routes.data = Snapshot::default();
                        this.routes.unknown_interfaces.clear();
                        this.routes.reanalyze();
                    }
                    Ok(snapshot) => {
                        this.routes.install_snapshot(snapshot);
                        if let Err(error) = result {
                            this.routes.status = error;
                        } else if let Some(change) = change {
                            if change.observed(&this.routes.data) {
                                this.routes.status = "ok";
                                let mut notes: HashMap<String, String> =
                                    this.prefs.get("routeNotes", HashMap::new());
                                if let Some(old) = change.before {
                                    notes.remove(&old.key());
                                }
                                if let Some(row) = change.after {
                                    if !memo.is_empty() {
                                        notes.insert(row.key(), memo.chars().take(100).collect());
                                    }
                                    this.routes.selected = Some(row);
                                }
                                this.prefs.set("routeNotes", notes);
                            } else {
                                this.routes.status = "writeError";
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
