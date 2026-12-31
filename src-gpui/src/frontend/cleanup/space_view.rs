use super::*;
impl Desktop {
    pub(super) fn space_view(&self, cx: &Context<Self>) -> AnyElement {
        let p = self.nav.palette;
        let s = &self.cleanup;
        let Some(info) = &s.data.info else {
            return div()
                .p_5()
                .child(if s.busy() {
                    tr("busy")
                } else {
                    s.message.clone()
                })
                .into_any_element();
        };
        let (total, free) = info.space;
        let used = total.saturating_sub(free);
        let ratio = if total > 0 {
            used as f32 / total as f32
        } else {
            0.
        };
        let panel = || {
            div()
                .rounded(px(8.))
                .border_1()
                .border_color(p.stroke)
                .bg(p.layer)
        };
        let summary = panel()
            .flex()
            .items_center()
            .gap_4()
            .p_4()
            .child(icon("PulseIcon", p.accent).size(px(36.)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(tr("physical")),
                            )
                            .child(if total == 0 {
                                "—".into()
                            } else {
                                format!(
                                    "{} {} / {}   {:.0}%",
                                    tr("used"),
                                    bytes(used),
                                    bytes(total),
                                    ratio * 100.
                                )
                            }),
                    )
                    .child(
                        div()
                            .h(px(8.))
                            .rounded(px(4.))
                            .bg(p.hover)
                            .overflow_hidden()
                            .child(div().h_full().w(relative(ratio)).bg(p.accent)),
                    )
                    .child(div().text_color(p.muted).child(format!(
                        "{}  {}",
                        tr("available"),
                        if total == 0 {
                            "—".into()
                        } else {
                            bytes(free)
                        }
                    ))),
            )
            .child(
                self.btn("space-compare", tr("compare"), None, Accent)
                    .inert_dimmed(s.busy())
                    .on_click(cx.listener(|this, _, _, cx| this.clean_action(11, cx))),
            );
        let q = self.process.query.trim().to_lowercase();
        let mut list = div()
            .id("space-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let mut heading = None;
        for (i, (key, desc, val)) in info.rows.iter().enumerate() {
            if !q.is_empty() && !format!("{key} {desc} {val}").to_lowercase().contains(&q) {
                continue;
            }
            let section = if [tr("hibernate"), tr("battery"), tr("dumps")].contains(key) {
                "recovery"
            } else {
                "paging"
            };
            if heading != Some(section) {
                list = list.child(
                    div()
                        .bg(p.hover)
                        .px_4()
                        .py_2()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tr(section)),
                );
                heading = Some(section);
            }
            list = list.child(
                div()
                    .px_4()
                    .py_3()
                    .border_b_1()
                    .border_color(p.stroke)
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        icon(
                            if section == "paging" {
                                "DiskIcon"
                            } else {
                                "ShieldIcon"
                            },
                            p.muted,
                        )
                        .size(px(18.)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(div().font_weight(FontWeight::SEMIBOLD).child(key.clone()))
                            .child(div().text_color(p.muted).child(desc.clone())),
                    )
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(val.clone()))
                    .child(
                        self.btn_small(format!("space-info-{i}"), tr("details"), None, Plain)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.clean_dialog(Some(Dialog::SpaceDetail(i)), cx)
                            })),
                    ),
            );
        }
        if heading.is_none() {
            list = list.child(div().p_5().child(tr("empty")))
        }
        let note = if s.busy() {
            tr("busy")
        } else if !s.message.is_empty() {
            s.message.clone()
        } else if info.pending {
            tr("pending")
        } else {
            tr("readOnly")
        };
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
                panel()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .child(list)
                    .child(
                        div()
                            .px_4()
                            .py_3()
                            .border_t_1()
                            .border_color(p.stroke)
                            .text_color(p.muted)
                            .child(note),
                    ),
            )
            .into_any_element()
    }
}
