//! Group picker. The scan and search state lives only as long as this dialog.
use super::*;
use app_routing::{
    Target,
    catalog::{Catalog, installer},
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const FILES: usize = 0;
const FOLDER: usize = 1;
const SYSTEM: usize = 2;

fn target_name(t: &Target) -> String {
    if !t.label.is_empty() {
        tr(&t.label)
    } else if !t.name.is_empty() {
        t.name.clone()
    } else {
        leaf(&t.path).into()
    }
}
fn leaf(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

pub(super) fn summary(r: &Rule) -> (String, String) {
    let first = r
        .targets
        .first()
        .map(target_name)
        .unwrap_or_else(|| leaf(&r.exe).into());
    let count = r.targets.len().max(1);
    let detail = if !r.folder.is_empty() {
        format!("{}  ·  {}", r.folder, count)
    } else if count > 1 {
        format!("{}  ·  {}", leaf(&r.exe), count)
    } else {
        leaf(&r.exe).into()
    };
    let title = if r.folder.is_empty() {
        first.trim_end_matches(".exe").to_owned()
    } else {
        leaf(&r.folder).to_owned()
    };
    (title, detail)
}
struct Row {
    target: Target,
    checked: bool,
    nested: bool,
    info: String,
    title: String,
    search: String,
}
#[derive(Default)]
struct Choices {
    rows: Vec<Row>,
    warning: Option<&'static str>,
}
impl Choices {
    fn load(&mut self, cat: Catalog, root: &str, selected: Option<&[Target]>) {
        let mut paths = std::collections::HashSet::new();
        let mut ids = std::collections::HashSet::new();
        for t in selected.unwrap_or_default() {
            paths.insert(t.path.to_lowercase());
            if !t.package.is_empty() {
                ids.insert(&t.package);
            }
        }
        self.warning = cat.warning;
        self.rows = cat
            .rows
            .into_iter()
            .map(|target| {
                let title = target_name(&target);
                let path = target.path.to_lowercase();
                let checked =
                    selected.is_none() || paths.contains(&path) || ids.contains(&target.package);
                let relative = target
                    .path
                    .strip_prefix(root)
                    .unwrap_or(&target.path)
                    .trim_start_matches('\\');
                let nested = !root.is_empty() && relative.contains('\\');
                let info = if !target.package.is_empty() || !target.label.is_empty() {
                    leaf(&target.path).to_owned()
                } else {
                    relative
                        .rsplit_once('\\')
                        .map(|v| v.0.to_owned())
                        .unwrap_or_default()
                };
                let search = format!("{} {}", title.to_lowercase(), path);
                Row {
                    target,
                    checked,
                    nested,
                    info,
                    title,
                    search,
                }
            })
            .collect()
    }
}

pub(super) struct Picker {
    tab: usize,
    folder: String,
    recursive: bool,
    tabs: [Choices; 3],
    filter: Entity<InputState>,
    _watch: Subscription,
    visible: Vec<usize>,
    busy: Option<usize>,
    cancel: Arc<AtomicBool>,
}
impl Drop for Picker {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed)
    }
}
impl Picker {
    fn refresh(&mut self, cx: &App) {
        let needle = self.filter.read(cx).value().trim().to_lowercase();
        self.visible = self.tabs[self.tab]
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| (self.recursive || !r.nested) && r.search.contains(&needle))
            .map(|(i, _)| i)
            .collect();
    }
    fn selected(&self) -> impl Iterator<Item = &Row> {
        self.tabs[self.tab]
            .rows
            .iter()
            .filter(|r| r.checked && (!r.nested || self.recursive))
    }
}
impl Desktop {
    fn routing_picker(&mut self) -> Option<&mut Picker> {
        self.split.draft.as_mut()?.picker.as_mut()
    }
    pub(super) fn picker_open(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.split.draft.as_mut() else {
            return;
        };
        let filter = cx.new(|cx| InputState::new(w, cx));
        let watch = cx.subscribe_in(&filter, w, |this, _, event, _, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(p) = this.routing_picker()
            {
                p.refresh(cx);
                cx.notify();
            }
        });
        let group = &d.item;
        let tab = if !group.folder.is_empty() {
            FOLDER
        } else if group
            .targets
            .iter()
            .any(|t| !t.package.is_empty() || !t.label.is_empty())
        {
            SYSTEM
        } else {
            FILES
        };
        let mut picker = Picker {
            tab,
            filter,
            _watch: watch,
            folder: group.folder.clone(),
            recursive: group.folder.is_empty() || group.recursive,
            tabs: Default::default(),
            visible: vec![],
            busy: None,
            cancel: Arc::new(AtomicBool::new(false)),
        };
        if !group.exe.is_empty() && (tab != FOLDER || group.excluded.is_empty()) {
            picker.tabs[tab].load(
                Catalog {
                    rows: group.entries(),
                    warning: None,
                },
                &picker.folder,
                None,
            );
        }
        if tab == FOLDER && !group.excluded.is_empty() {
            let mut all = group.entries();
            all.extend(group.excluded.iter().cloned().map(Target::file));
            picker.tabs[FOLDER].load(
                Catalog {
                    rows: all,
                    warning: None,
                },
                &picker.folder,
                Some(&group.targets),
            );
        }
        picker.refresh(cx);
        d.error = None;
        d.picker = Some(picker);
        if tab == SYSTEM {
            self.read_catalog(SYSTEM, false, cx);
        }
        cx.notify()
    }
    fn read_catalog(&mut self, tab: usize, rescan: bool, cx: &mut Context<Self>) {
        let test = self.split_test();
        let Some(p) = self.routing_picker() else {
            return;
        };
        if p.busy.is_some() {
            return;
        }
        p.busy = Some(tab);
        let cancel = p.cancel.clone();
        let folder = p.folder.clone();
        let future = cx.background_executor().spawn(async move {
            if test {
                if tab == SYSTEM {
                    return Catalog {
                        rows: vec![
                            Target {
                                path: r"C:\Windows\explorer.exe".into(),
                                label: "explorer".into(),
                                ..Default::default()
                            },
                            Target {
                                path: r"C:\Windows\System32\mstsc.exe".into(),
                                label: "rdp".into(),
                                ..Default::default()
                            },
                        ],
                        warning: None,
                    };
                }
                return Catalog::files(
                    [
                        "Sample.exe",
                        "Helper.exe",
                        "Uninstall.exe",
                        r"bin\Child.exe",
                    ]
                    .map(|s| format!(r"{folder}\{s}")),
                );
            }
            if tab == SYSTEM {
                Catalog::system()
            } else {
                Catalog::scan(&folder, &cancel)
            }
        });
        let guard = p.cancel.clone();
        cx.spawn(async move |this, cx| {
            let mut result = future.await;
            if guard.load(Ordering::Relaxed) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                let Some(p) = this.routing_picker() else {
                    return;
                };
                if !Arc::ptr_eq(&guard, &p.cancel) {
                    return;
                }
                p.busy = None;
                if tab == SYSTEM {
                    let old: Vec<_> = p.tabs[tab]
                        .rows
                        .iter()
                        .filter(|r| r.checked)
                        .map(|r| r.target.clone())
                        .collect();
                    p.tabs[tab].load(result, "", Some(&old));
                    if p.tabs[tab].rows.iter().filter(|r| r.checked).count() != old.len() {
                        p.tabs[tab].warning = Some("skipped");
                    }
                } else {
                    let excluded: std::collections::HashSet<_> = if rescan {
                        p.tabs[tab]
                            .rows
                            .iter()
                            .filter(|r| !r.checked)
                            .map(|r| r.target.path.to_lowercase())
                            .collect()
                    } else {
                        Default::default()
                    };
                    if result.rows.is_empty() && result.warning.is_none() {
                        result.warning = Some("noExe");
                    }
                    p.tabs[tab].load(result, &p.folder, None);
                    for row in &mut p.tabs[tab].rows {
                        if excluded.contains(&row.target.path.to_lowercase()) {
                            row.checked = false;
                        }
                    }
                }
                p.refresh(cx);
                cx.notify();
            });
        })
        .detach()
    }
    fn choose_paths(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        let test = self.split_test();
        let Some(p) = self.routing_picker() else {
            return;
        };
        if p.busy.is_some() {
            return;
        }
        let tab = p.tab;
        if test {
            if tab == FOLDER {
                p.folder = r"C:\Sample".into();
                self.read_catalog(tab, false, cx)
            } else {
                p.tabs[FILES].load(
                    Catalog::files([
                        r"C:\Sample\Manual.exe".into(),
                        r"C:\Sample\Other.exe".into(),
                    ]),
                    "",
                    None,
                );
                p.refresh(cx);
                cx.notify();
            }
            return;
        }
        let guard = p.cancel.clone();
        let dialog = rfd::AsyncFileDialog::new().set_parent(w);
        let folder = (tab == FOLDER).then(|| dialog.clone().pick_folder());
        let files = (tab == FILES).then(|| dialog.add_filter("Windows", &["exe"]).pick_files());
        cx.spawn_in(w, async move |this, cx| {
            let paths = match (folder, files) {
                (Some(f), _) => f.await.map(|f| vec![f]),
                (_, Some(f)) => f.await,
                _ => None,
            };
            let Some(paths) = paths else { return };
            let _ = this.update_in(cx, |this, w, cx| {
                let Some(p) = this.routing_picker() else {
                    return;
                };
                if !Arc::ptr_eq(&guard, &p.cancel) {
                    return;
                }
                p.filter.update(cx, |s, cx| s.set_value("", w, cx));
                if tab == FOLDER {
                    let Some(path) = paths.first().and_then(|f| f.path().to_str()) else {
                        return;
                    };
                    let rescan = p.folder.eq_ignore_ascii_case(path);
                    p.folder = path.into();
                    this.read_catalog(tab, rescan, cx);
                } else {
                    p.tabs[FILES].load(
                        Catalog::files(
                            paths
                                .into_iter()
                                .map(|f| f.path().to_str().unwrap_or_default().to_owned()),
                        ),
                        "",
                        None,
                    );
                    p.refresh(cx);
                }
                cx.notify();
            });
        })
        .detach()
    }

    fn picker_next(&mut self, cx: &mut Context<Self>) {
        let Some(d) = &mut self.split.draft else {
            return;
        };
        let Some(p) = &d.picker else { return };
        if p.busy.is_some() {
            return;
        }
        let mut entries: Vec<_> = p.selected().map(|r| r.target.clone()).collect();
        if p.tab == FILES && p.tabs[FILES].rows.is_empty() {
            let path = d
                .path
                .read(cx)
                .value()
                .trim()
                .trim_matches('"')
                .replace('/', "\\");
            if !path.is_empty() {
                entries.push(Target::file(path));
            }
        }
        let Some(first) = entries.first() else {
            d.error = Some("pick");
            cx.notify();
            return;
        };
        let mut item = d.item.clone();
        item.exe = first.path.clone();
        item.targets = entries;
        item.folder = if p.tab == FOLDER {
            p.folder.clone()
        } else {
            String::new()
        };
        item.recursive = p.tab == FOLDER && p.recursive;
        item.excluded = if p.tab == FOLDER {
            p.tabs[FOLDER]
                .rows
                .iter()
                .filter(|r| !r.checked)
                .map(|r| r.target.path.clone())
                .collect()
        } else {
            Vec::new()
        };
        // Explorer can start unrelated desktop applications. Only inherit if the
        // user explicitly opts in for a new system application rule.
        if p.tab == SYSTEM && d.item.exe.is_empty() {
            item.children = false;
        }
        if let Err(key) = item.validate(&self.split.rules, d.pos) {
            d.error = Some(key);
        } else {
            d.item = item;
            d.error = None;
            d.picker = None;
        }
        cx.notify()
    }
    pub(in crate::frontend) fn split_cancel(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(d) = &mut self.split.draft
            && d.delete
        {
            d.delete = false
        } else if let Some(d) = &mut self.split.draft
            && d.picker.is_some()
            && !d.item.exe.is_empty()
        {
            d.picker = None;
            d.error = None;
        } else {
            self.split.close();
        }
        self.nav.focus.focus(w, cx);
        cx.notify();
    }
    fn pick_change(&mut self, update: impl FnOnce(&mut Picker), cx: &mut Context<Self>) {
        if let Some(d) = &mut self.split.draft
            && let Some(p) = &mut d.picker
        {
            d.error = None;
            update(p);
            p.refresh(cx);
            cx.notify()
        }
    }
    pub(super) fn picker_body(
        &self,
        d: &Draft,
        pick: &Picker,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let p = self.nav.palette;
        let tab = pick.tab;
        let data = &pick.tabs[tab];
        let mut buttons = div().flex().gap_1();
        for (id, key) in ["files", "folder", "system"].into_iter().enumerate() {
            buttons = buttons.child(
                self.btn(format!("pick-tab-{id}"), tr(key), None, Plain)
                    .flex_1()
                    .when(tab == id, |btn| {
                        btn.text_color(p.accent).bg(p.control_checked)
                    })
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if this
                            .routing_picker()
                            .is_none_or(|p| p.busy.is_some() || p.tab == id)
                        {
                            return;
                        }
                        if let Some(p) = this.routing_picker() {
                            p.filter.update(cx, |s, cx| s.set_value("", w, cx));
                        }
                        this.pick_change(|p| p.tab = id, cx);
                        if id == SYSTEM
                            && this
                                .routing_picker()
                                .is_some_and(|p| p.tabs[id].rows.is_empty())
                        {
                            this.read_catalog(id, false, cx);
                        }
                    })),
            );
        }
        let mut body = div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_size(theme::font(20.))
                    .child(tr("pick")),
            )
            .child(buttons);
        if tab != SYSTEM {
            let mut source = div().flex().items_center().gap_2();
            source = if tab == FILES && data.rows.is_empty() {
                source.child(div().flex_1().min_w_0().child(widgets::input(&d.path)))
            } else {
                let name = if tab == FOLDER {
                    if pick.folder.is_empty() {
                        tr("folder")
                    } else {
                        pick.folder.clone()
                    }
                } else {
                    format!("{}  ·  {}", tr("files"), data.rows.len())
                };
                source.child(div().min_w_0().flex_1().truncate().child(name))
            };
            if tab == FOLDER && !pick.folder.is_empty() {
                source = source.child(
                    self.btn_small("pick-refresh", tr("scan"), None, Plain)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.read_catalog(FOLDER, true, cx)),
                        ),
                );
            }
            body = body.child(
                source.child(
                    self.btn(
                        "split-browse",
                        tr(if tab == FOLDER {
                            "browseFolder"
                        } else {
                            "choose"
                        }),
                        None,
                        Plain,
                    )
                    .on_click(cx.listener(|this, _, w, cx| this.choose_paths(w, cx))),
                ),
            );
        }
        if tab == FOLDER {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .child(
                        div()
                            .id("pick-deep")
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .child(mark(pick.recursive, false, p))
                            .child(tr("recursive"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_change(|p| p.recursive = !p.recursive, cx)
                            })),
                    )
                    .child(
                        self.btn_small("pick-exclude", tr("exclude"), None, Plain)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pick_change(
                                    |p| {
                                        for r in &mut p.tabs[FOLDER].rows {
                                            if installer(&r.target.path) {
                                                r.checked = false;
                                            }
                                        }
                                    },
                                    cx,
                                )
                            })),
                    ),
            );
        }
        if tab != FILES || !data.rows.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon("SearchIcon", p.muted))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .child(widgets::input(&pick.filter))
                            .when(pick.filter.read(cx).value().is_empty(), |d| {
                                d.child(widgets::placeholder(
                                    tr("findApp").into(),
                                    px(10.),
                                    px(6.),
                                    &p,
                                ))
                            }),
                    ),
            );
            let count = pick.visible.len();
            let checked = pick
                .visible
                .iter()
                .filter(|i| data.rows[**i].checked)
                .count();
            let all = checked == count && count != 0;
            let top = div()
                .id("pick-all")
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .cursor_pointer()
                .border_b_1()
                .border_color(p.stroke)
                .child(mark(all, checked != 0 && !all, p))
                .child(div().flex_1().child(tr("all")))
                .child(format!("{}  ·  {count}", tr("path")))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.pick_change(
                        |p| {
                            for i in &p.visible {
                                p.tabs[p.tab].rows[*i].checked = !all;
                            }
                        },
                        cx,
                    )
                }));
            let desktop = cx.entity().downgrade();
            let height = (f32::from(w.viewport_size().height) * 0.90 - 370.).clamp(100., 290.);
            let list = uniform_list(
                ("pick-list", tab),
                count,
                move |range: std::ops::Range<usize>, _: &mut Window, cx: &mut App| {
                    let Some(entity) = desktop.upgrade() else {
                        return Vec::new();
                    };
                    let Some(picker) = entity
                        .read(cx)
                        .split
                        .draft
                        .as_ref()
                        .and_then(|d| d.picker.as_ref())
                    else {
                        return vec![];
                    };
                    let mut rows = Vec::with_capacity(range.len());
                    for n in range {
                        let Some(&i) = picker.visible.get(n) else {
                            continue;
                        };
                        let r = &picker.tabs[picker.tab].rows[i];
                        let weak = desktop.clone();
                        let mut row = div()
                            .id(("pick-item", i))
                            .h(px(45.))
                            .w_full()
                            .flex()
                            .items_center()
                            .px_3()
                            .gap_2()
                            .cursor_pointer()
                            .hover(move |s| s.bg(p.hover))
                            .child(mark(r.checked, false, p))
                            .child(icon("AppsIcon", p.muted).size(px(18.)))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .child(div().truncate().child(r.title.clone()))
                                    .when(!r.info.is_empty(), |d| {
                                        d.child(
                                            div()
                                                .truncate()
                                                .text_size(theme::font(11.))
                                                .text_color(p.muted)
                                                .child(r.info.clone()),
                                        )
                                    }),
                            );
                        if installer(&r.target.path) {
                            row = row.child(
                                div()
                                    .text_size(theme::font(11.))
                                    .text_color(p.danger)
                                    .child(tr("installer")),
                            );
                        } else if tab == SYSTEM {
                            row = row.child(
                                div()
                                    .text_size(theme::font(11.))
                                    .text_color(p.muted)
                                    .child(tr(if r.target.package.is_empty() {
                                        "desktop"
                                    } else {
                                        "package"
                                    })),
                            );
                        }
                        rows.push(row.on_click(move |_, _, cx| {
                            let _ = weak.update(cx, |this, cx| {
                                this.pick_change(
                                    |p| {
                                        if let Some(row) = p.tabs[tab].rows.get_mut(i) {
                                            row.checked = !row.checked;
                                        }
                                    },
                                    cx,
                                )
                            });
                        }));
                    }
                    rows
                },
            )
            .h(px(height))
            .w_full();
            body = body
                .child(
                    div()
                        .border_1()
                        .border_color(p.stroke)
                        .rounded(px(6.))
                        .overflow_hidden()
                        .child(top)
                        .when_else(
                            pick.busy.is_some() || count == 0,
                            |el| {
                                el.child(div().p_4().text_color(p.muted).child(tr(
                                    if pick.busy.is_some() {
                                        "loading"
                                    } else {
                                        "none"
                                    },
                                )))
                            },
                            |el| el.child(list),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .gap_2()
                        .child(div().text_color(p.accent).child(format!(
                            "{} {}",
                            tr("selected"),
                            pick.selected().count()
                        )))
                        .child(div().text_color(p.muted).child(tr("together"))),
                );
        } else {
            body = body.child(div().text_color(p.muted).child(tr("manual")));
        }
        if let Some(e) = d.error.or(data.warning) {
            body = body.child(div().text_color(p.danger).child(tr(e)));
        }
        body.child(
            div()
                .flex()
                .gap_2()
                .child(
                    self.btn("pick-next", label("shell.routes.next"), None, Accent)
                        .flex_1()
                        .on_click(cx.listener(|this, _, _, cx| this.picker_next(cx))),
                )
                .child(
                    self.btn("pick-cancel", label("shell.routes.cancel"), None, Plain)
                        .flex_1()
                        .on_click(cx.listener(|this, _, w, cx| this.split_cancel(w, cx))),
                ),
        )
        .into_any_element()
    }
}
fn mark(on: bool, partial: bool, p: theme::Palette) -> Div {
    div()
        .size(px(16.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .border_1()
        .border_color(if on || partial { p.accent } else { p.muted })
        .when(on || partial, |d| d.bg(p.accent))
        .when(on, |d| {
            d.child(icon("CheckIcon", p.on_accent).size(px(12.)))
        })
        .when(partial, |d| {
            d.child(div().w(px(8.)).h(px(2.)).bg(p.on_accent))
        })
}
