//! Structured System Scan page: scans System Junk (caches, diagnostic logs, broken startup
//! agents, iOS caches/backups, Trash, Downloads), App Junk (Xcode, WeChat, terminals, Electron
//! apps' caches & runtime logs, Other Apps, Installers), and Internet Junk (Mail cache, Safari,
//! Chrome/browsers, Download logs), with tri-state selection, expandable file paths, click-to-
//! reveal in Finder, batch selection bar, and one-click Clean Up through Broom's safe Executor.

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Disableable as _, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{bytes as fmt_bytes, l, tilde};
use disk_core::model::ReclaimItem;
use disk_core::system_scan::{SystemCategory, SystemCategoryKind, SystemJunkGroup};

use crate::app_model::{AppModel, Phase};
use crate::views::components::{
    amount, big_number_bytes, card_surface, glass_border_color, glass_toolbar_bg, icon_px,
    tier_badge,
};
use crate::views::thumbnail::app_icon_tile;

pub struct SystemScanView {
    pub model: Entity<AppModel>,
    expanded_groups: HashSet<String>,
    query: String,
    input: Entity<InputState>,
    last_zh: bool,
}

impl SystemScanView {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(l("搜索缓存、日志或应用", "Search caches, logs, or apps"))
        });
        cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.query = input.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        SystemScanView {
            model,
            expanded_groups: HashSet::new(),
            query: String::new(),
            input,
            last_zh: disk_core::fmt::is_chinese(),
        }
    }

    fn toggle_group(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.expanded_groups.contains(id) {
            self.expanded_groups.remove(id);
        } else {
            self.expanded_groups.insert(id.to_string());
        }
        cx.notify();
    }

    fn category_meta(kind: SystemCategoryKind) -> (IconName, Rgba) {
        match kind {
            SystemCategoryKind::SystemJunk => (IconName::Settings, rgb(0xf59e0b)),
            SystemCategoryKind::AppJunk => (IconName::LayoutGrid, rgb(0xf97316)),
            SystemCategoryKind::InternetJunk => (IconName::Globe, rgb(0x0ea5e9)),
        }
    }

    fn tri_checkbox(
        id: String,
        all: bool,
        some: bool,
        color: Rgba,
        cx: &App,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        div()
            .id(ElementId::Name(id.into()))
            .size(px(18.))
            .rounded(px(5.))
            .flex_shrink_0()
            .cursor_pointer()
            .flex()
            .items_center()
            .justify_center()
            .when(all || some, |d| d.bg(color))
            .when(!all && !some, |d| {
                d.border_1()
                    .border_color(cx.theme().muted_foreground.opacity(0.45))
                    .hover(|d| d.border_color(color))
            })
            .when(all, |d| {
                d.child(icon_px(IconName::Check, px(11.), white()))
            })
            .when(some, |d| {
                d.child(div().w(px(8.)).h(px(2.)).rounded_full().bg(white()))
            })
            .on_click(on_click)
            .into_any_element()
    }

    fn toolbar_chip(
        id: &'static str,
        label: String,
        active: bool,
        cx: &App,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let dark = cx.theme().mode.is_dark();
        div()
            .id(id)
            .px(px(9.))
            .py(px(4.))
            .rounded(px(7.))
            .text_size(px(12.))
            .line_height(px(16.))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .when(active, |d| {
                d.bg(cx.theme().primary.opacity(if dark { 0.22 } else { 0.13 }))
                    .text_color(cx.theme().primary)
            })
            .when(!active, |d| {
                d.text_color(cx.theme().muted_foreground).hover(|d| {
                    d.text_color(cx.theme().foreground).bg(if dark {
                        white().opacity(0.07)
                    } else {
                        black().opacity(0.05)
                    })
                })
            })
            .child(label)
            .on_click(on_click)
            .into_any_element()
    }

    fn render_leaf_item(
        &self,
        item: &ReclaimItem,
        selected: bool,
        demo: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = cx.theme().mode.is_dark();
        let id_toggle = item.id.clone();
        let reveal_path = item.path.clone().filter(|_| !demo);
        let hover_bg = if dark {
            white().opacity(0.045)
        } else {
            black().opacity(0.03)
        };

        div()
            .id(ElementId::Name(format!("ss-leaf-{}", item.id).into()))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .pl(px(46.))
            .pr(px(16.))
            .py(px(7.))
            .rounded(px(7.))
            .hover(move |d| d.bg(hover_bg))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    .child(
                        div().pt(px(1.)).child(Self::tri_checkbox(
                            format!("ss-lchk-{}", item.id),
                            selected,
                            false,
                            rgb(0x007aff),
                            cx,
                            cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.model.update(cx, |m, cx| {
                                    if selected {
                                        m.apply_system_scan_selection(
                                            &[],
                                            std::slice::from_ref(&id_toggle),
                                            cx,
                                        );
                                    } else {
                                        m.apply_system_scan_selection(
                                            std::slice::from_ref(&id_toggle),
                                            &[],
                                            cx,
                                        );
                                    }
                                });
                            }),
                        )),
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
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .child(
                                        div()
                                            .text_size(px(12.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(item.label.clone()),
                                    )
                                    .child(tier_badge(item.tier)),
                            )
                            .when_some(item.path.clone(), |d, p| {
                                d.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate()
                                        .child(tilde(&p)),
                                )
                            })
                            .when(!item.warnings.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(rgb(0xff9f0a))
                                        .child(item.warnings.join(" · ")),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .flex_shrink_0()
                    .when_some(reveal_path, |d, p| {
                        d.child(
                            div()
                                .id(ElementId::Name(format!("ss-rev-{}", item.id).into()))
                                .size(px(24.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .opacity(0.6)
                                .hover(|d| d.opacity(1.0).bg(cx.theme().accent))
                                .child(icon_px(
                                    IconName::FolderOpen,
                                    px(13.),
                                    cx.theme().muted_foreground,
                                ))
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    crate::platform::reveal_in_finder(&p);
                                }),
                        )
                    })
                    .child(
                        div()
                            .min_w(px(64.))
                            .text_right()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child(amount(item)),
                    ),
            )
            .into_any_element()
    }

    fn render_group_row(
        &self,
        group: &SystemJunkGroup,
        selection: &HashSet<String>,
        demo: bool,
        last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = cx.theme().mode.is_dark();
        let expanded = self.expanded_groups.contains(&group.id);
        let ids: Vec<String> = group.items.iter().map(|i| i.id.clone()).collect();
        let sel_count = ids.iter().filter(|id| selection.contains(id.as_str())).count();
        let all_sel = !ids.is_empty() && sel_count == ids.len();
        let some_sel = sel_count > 0 && !all_sel;
        let sel_bytes: u64 = group
            .items
            .iter()
            .filter(|i| selection.contains(&i.id))
            .map(|i| i.estimate)
            .sum();
        let total_bytes = group.total_bytes();
        let total_records: Option<usize> = (total_bytes == 0).then(|| {
            group
                .items
                .iter()
                .filter_map(|i| i.records)
                .sum::<usize>()
        });

        let group_id = group.id.clone();
        let ids_click = ids.clone();

        let leaves: Vec<AnyElement> = if expanded {
            group
                .items
                .iter()
                .map(|it| self.render_leaf_item(it, selection.contains(&it.id), demo, cx))
                .collect()
        } else {
            Vec::new()
        };

        div()
            .flex()
            .flex_col()
            .when(!last, |d| {
                d.border_b_1().border_color(glass_border_color(cx))
            })
            .child(
                div()
                    .id(ElementId::Name(format!("ss-grp-{}", group.id).into()))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px(px(16.))
                    .py(px(11.))
                    .cursor_pointer()
                    .hover(|d| {
                        d.bg(if dark {
                            white().opacity(0.04)
                        } else {
                            black().opacity(0.025)
                        })
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_group(&group_id, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .child(Self::tri_checkbox(
                                format!("ss-gchk-{}", group.id),
                                all_sel,
                                some_sel,
                                rgb(0x007aff),
                                cx,
                                cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.model.update(cx, |m, cx| {
                                        if all_sel {
                                            m.apply_system_scan_selection(&[], &ids_click, cx);
                                        } else {
                                            m.apply_system_scan_selection(&ids_click, &[], cx);
                                        }
                                    });
                                }),
                            ))
                            .when_some(group.app_path.clone(), |d, ap| {
                                d.child(app_icon_tile(&Some(ap), &group.title, px(22.), demo))
                            })
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_baseline()
                                    .gap(px(10.))
                                    .overflow_hidden()
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .whitespace_nowrap()
                                            .child(group.title.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .text_color(cx.theme().muted_foreground)
                                            .truncate()
                                            .child(group.description.clone()),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .flex_shrink_0()
                            .when(sel_bytes > 0 && sel_bytes < total_bytes, |d| {
                                d.child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(cx.theme().primary)
                                        .child(l(
                                            &format!("已选 {}", fmt_bytes(sel_bytes)),
                                            &format!("{} selected", fmt_bytes(sel_bytes)),
                                        )),
                                )
                            })
                            .child(
                                div()
                                    .min_w(px(64.))
                                    .text_right()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(match total_records {
                                        Some(n) if n > 0 => l(
                                            &format!("{n} 条"),
                                            &format!("{n} records"),
                                        ),
                                        _ => fmt_bytes(total_bytes),
                                    }),
                            )
                            .child(icon_px(
                                if expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                },
                                px(14.),
                                cx.theme().muted_foreground,
                            )),
                    ),
            )
            .when(expanded, |d| {
                d.child(
                    div()
                        .pb(px(6.))
                        .flex()
                        .flex_col()
                        .children(leaves),
                )
            })
            .into_any_element()
    }

    fn render_category_card(
        &self,
        cat: &SystemCategory,
        selection: &HashSet<String>,
        demo: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (icon, accent) = Self::category_meta(cat.kind);
        let ids: Vec<String> = cat
            .groups
            .iter()
            .flat_map(|g| g.items.iter().map(|i| i.id.clone()))
            .collect();
        let sel_count = ids.iter().filter(|id| selection.contains(id.as_str())).count();
        let all_sel = !ids.is_empty() && sel_count == ids.len();
        let some_sel = sel_count > 0 && !all_sel;
        let total = cat.total_bytes();
        let selected_bytes: u64 = cat
            .groups
            .iter()
            .flat_map(|g| g.items.iter())
            .filter(|i| selection.contains(&i.id))
            .map(|i| i.estimate)
            .sum();

        let ids_click = ids.clone();
        let group_count = cat.groups.len();
        let rows: Vec<AnyElement> = cat
            .groups
            .iter()
            .enumerate()
            .map(|(idx, g)| self.render_group_row(g, selection, demo, idx + 1 == group_count, cx))
            .collect();

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            // Category header (matches screenshots #2 / #3 / #4 rhythm).
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(9.))
                            .child(
                                div()
                                    .size(px(26.))
                                    .rounded(px(7.))
                                    .bg(accent.opacity(0.16))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon_px(icon, px(15.), accent.into())),
                            )
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(accent)
                                    .child(cat.kind.title()),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(l(
                                        &format!("共 {}，已选择", fmt_bytes(total)),
                                        &format!("Total {}, selected", fmt_bytes(total)),
                                    )),
                            )
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(accent)
                                    .child(fmt_bytes(selected_bytes)),
                            ),
                    )
                    .child(Self::tri_checkbox(
                        format!("ss-cchk-{:?}", cat.kind),
                        all_sel,
                        some_sel,
                        accent,
                        cx,
                        cx.listener(move |this, _, _, cx| {
                            this.model.update(cx, |m, cx| {
                                if all_sel {
                                    m.apply_system_scan_selection(&[], &ids_click, cx);
                                } else {
                                    m.apply_system_scan_selection(&ids_click, &[], cx);
                                }
                            });
                        }),
                    )),
            )
            .child(
                card_surface(cx)
                    .rounded(px(14.))
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .into_any_element()
    }
}

impl Render for SystemScanView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let zh = disk_core::fmt::is_chinese();
        if zh != self.last_zh {
            self.last_zh = zh;
            self.input.update(cx, |inp, cx| {
                inp.set_placeholder(
                    l("搜索缓存、日志或应用", "Search caches, logs, or apps"),
                    window,
                    cx,
                );
            });
        }
        let (report, loading, selection, demo, phase) = {
            let m = self.model.read(cx);
            (
                m.system_scan.clone(),
                m.system_scan_loading,
                m.system_scan_selection.clone(),
                m.is_demo(),
                m.phase.clone(),
            )
        };

        let q = self.query.trim().to_lowercase();
        let filtered_cats: Vec<SystemCategory> = report
            .as_ref()
            .map(|r| {
                r.categories
                    .iter()
                    .filter_map(|cat| {
                        let groups: Vec<SystemJunkGroup> = cat
                            .groups
                            .iter()
                            .filter_map(|g| {
                                let g_match = q.is_empty()
                                    || g.title.to_lowercase().contains(&q)
                                    || g.description.to_lowercase().contains(&q);
                                let items: Vec<ReclaimItem> = g
                                    .items
                                    .iter()
                                    .filter(|i| {
                                        g_match
                                            || i.label.to_lowercase().contains(&q)
                                            || i.path
                                                .as_deref()
                                                .is_some_and(|p| p.to_lowercase().contains(&q))
                                    })
                                    .cloned()
                                    .collect();
                                (!items.is_empty()).then(|| SystemJunkGroup {
                                    id: g.id.clone(),
                                    title: g.title.clone(),
                                    description: g.description.clone(),
                                    app_path: g.app_path.clone(),
                                    items,
                                })
                            })
                            .collect();
                        (!groups.is_empty()).then(|| SystemCategory {
                            kind: cat.kind,
                            groups,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();

        let all_visible_items: Vec<&ReclaimItem> = filtered_cats
            .iter()
            .flat_map(|c| c.groups.iter())
            .flat_map(|g| g.items.iter())
            .collect();
        let all_ids: Vec<String> = all_visible_items.iter().map(|i| i.id.clone()).collect();
        let pre_ids: Vec<String> = all_visible_items
            .iter()
            .filter(|i| i.preselected)
            .map(|i| i.id.clone())
            .collect();
        let non_pre_ids: Vec<String> = all_visible_items
            .iter()
            .filter(|i| !i.preselected)
            .map(|i| i.id.clone())
            .collect();
        let visible_group_ids: Vec<String> = filtered_cats
            .iter()
            .flat_map(|c| c.groups.iter().map(|g| g.id.clone()))
            .collect();
        let all_expanded = !visible_group_ids.is_empty()
            && visible_group_ids
                .iter()
                .all(|id| self.expanded_groups.contains(id));

        let total_found: u64 = report.as_ref().map_or(0, |r| r.total_bytes());
        let selected_items: Vec<ReclaimItem> = report
            .as_ref()
            .map(|r| {
                r.all_items()
                    .into_iter()
                    .filter(|i| selection.contains(&i.id))
                    .collect()
            })
            .unwrap_or_default();
        let sel_count = selected_items.len();
        let sel_bytes: u64 = selected_items.iter().map(|i| i.estimate).sum();
        let cleaning = matches!(phase, Phase::Cleaning { .. });
        let dark = cx.theme().mode.is_dark();

        let cards: Vec<AnyElement> = filtered_cats
            .iter()
            .map(|cat| self.render_category_card(cat, &selection, demo, cx))
            .collect();

        let all_selected = !all_ids.is_empty()
            && all_ids.iter().all(|id| selection.contains(id.as_str()));
        let is_exact_safe = !pre_ids.is_empty()
            && pre_ids.iter().all(|id| selection.contains(id.as_str()))
            && non_pre_ids.iter().all(|id| !selection.contains(id.as_str()));

        let ids_all_click = all_ids.clone();
        let ids_clear_click = all_ids.clone();

        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .id("system-scan-body")
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(18.))
                            .max_w(px(1060.))
                            .w_full()
                            .px(px(32.))
                            .pt(px(22.))
                            .pb(px(36.))
                            // Hero header
                            .child(
                                div()
                                    .flex()
                                    .flex_wrap()
                                    .items_end()
                                    .justify_between()
                                    .gap_4()
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(4.))
                                            .child(
                                                div()
                                                    .flex()
                                                    .items_baseline()
                                                    .gap(px(10.))
                                                    .child(big_number_bytes(total_found, px(40.), cx))
                                                    .child(
                                                        div()
                                                            .text_sm()
                                                            .text_color(cx.theme().muted_foreground)
                                                            .child(l("系统与应用垃圾可清理", "of system, app & web junk found")),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(l(
                                                        "扫描系统缓存、崩溃诊断日志、各个应用的缓存与运行日志、浏览器缓存与残留启动项；点击任意分组展开明细。",
                                                        "Scans system caches, diagnostic logs, per-app caches and runtime logs, browser caches, and broken startup agents.",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(8.))
                                            .child(
                                                div().w(px(210.)).child(
                                                    Input::new(&self.input)
                                                        .small()
                                                        .cleanable(true)
                                                        .prefix(icon_px(
                                                            IconName::Search,
                                                            px(14.),
                                                            cx.theme().muted_foreground,
                                                        )),
                                                ),
                                            )
                                            .child(
                                                Button::new("ss-rescan")
                                                    .outline()
                                                    .small()
                                                    .icon(IconName::RotateCw)
                                                    .label(if loading {
                                                        l("扫描中…", "Scanning…")
                                                    } else {
                                                        l("重新扫描", "Rescan")
                                                    })
                                                    .disabled(loading)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.model.update(cx, |m, cx| {
                                                            m.run_system_scan(cx);
                                                        });
                                                    })),
                                            ),
                                    ),
                            )
                            // Batch toolbar
                            .when(!cards.is_empty(), |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .px(px(10.))
                                        .py(px(6.))
                                        .rounded(px(10.))
                                        .bg(if dark {
                                            rgb(0x252935).opacity(0.55)
                                        } else {
                                            rgb(0xffffff).opacity(0.62)
                                        })
                                        .border_1()
                                        .border_color(glass_border_color(cx))
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(4.))
                                                .when(!pre_ids.is_empty(), |d| {
                                                    d.child(Self::toolbar_chip(
                                                        "ss-safe",
                                                        l("仅选推荐", "Safe Only"),
                                                        is_exact_safe,
                                                        cx,
                                                        cx.listener(move |this, _, _, cx| {
                                                            this.model.update(cx, |m, cx| {
                                                                m.apply_system_scan_selection(
                                                                    &pre_ids,
                                                                    &non_pre_ids,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                    ))
                                                })
                                                .child(Self::toolbar_chip(
                                                    "ss-all",
                                                    if all_selected {
                                                        l("取消全选", "Deselect All")
                                                    } else {
                                                        l("全选", "Select All")
                                                    },
                                                    all_selected,
                                                    cx,
                                                    cx.listener(move |this, _, _, cx| {
                                                        this.model.update(cx, |m, cx| {
                                                            if all_selected {
                                                                m.apply_system_scan_selection(
                                                                    &[],
                                                                    &ids_all_click,
                                                                    cx,
                                                                );
                                                            } else {
                                                                m.apply_system_scan_selection(
                                                                    &ids_all_click,
                                                                    &[],
                                                                    cx,
                                                                );
                                                            }
                                                        });
                                                    }),
                                                ))
                                                .when(sel_count > 0, |d| {
                                                    d.child(Self::toolbar_chip(
                                                        "ss-clear",
                                                        l("清空选择", "Clear"),
                                                        false,
                                                        cx,
                                                        cx.listener(move |this, _, _, cx| {
                                                            this.model.update(cx, |m, cx| {
                                                                m.apply_system_scan_selection(
                                                                    &[],
                                                                    &ids_clear_click,
                                                                    cx,
                                                                );
                                                            });
                                                        }),
                                                    ))
                                                }),
                                        )
                                        .child(Self::toolbar_chip(
                                            "ss-expand",
                                            if all_expanded {
                                                l("全部收起", "Collapse All")
                                            } else {
                                                l("全部展开", "Expand All")
                                            },
                                            false,
                                            cx,
                                            cx.listener(move |this, _, _, cx| {
                                                if all_expanded {
                                                    for id in &visible_group_ids {
                                                        this.expanded_groups.remove(id);
                                                    }
                                                } else {
                                                    for id in &visible_group_ids {
                                                        this.expanded_groups.insert(id.clone());
                                                    }
                                                }
                                                cx.notify();
                                            }),
                                        )),
                                )
                            })
                            // Loading / Empty / Category cards
                            .when(loading && cards.is_empty(), |d| {
                                d.child(
                                    div()
                                        .py(px(64.))
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap_3()
                                        .child(
                                            Spinner::new()
                                                .with_size(Size::Medium)
                                                .color(cx.theme().primary),
                                        )
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(l(
                                                    "正在扫描系统缓存、运行日志与上网垃圾…",
                                                    "Scanning system caches, runtime logs, and browser caches…",
                                                )),
                                        ),
                                )
                            })
                            .when(!loading && cards.is_empty(), |d| {
                                d.child(
                                    div()
                                        .py(px(64.))
                                        .flex()
                                        .flex_col()
                                        .items_center()
                                        .gap_2()
                                        .child(icon_px(
                                            IconName::Sparkles,
                                            px(26.),
                                            cx.theme().primary.opacity(0.65),
                                        ))
                                        .child(
                                            div()
                                                .text_sm()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(if q.is_empty() {
                                                    l("系统很干净，暂无可清理项", "Your system looks clean — nothing to remove")
                                                } else {
                                                    l("没有匹配的垃圾项", "No matching items")
                                                }),
                                        ),
                                )
                            })
                            .when(!cards.is_empty(), |d| {
                                d.child(div().flex().flex_col().gap(px(22.)).children(cards))
                            }),
                    ),
            )
            // Pinned Liquid Glass bottom Clean Up bar.
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .px(px(28.))
                    .py(px(12.))
                    .border_t_1()
                    .border_color(glass_border_color(cx))
                    .bg(glass_toolbar_bg(cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(l(
                                        &format!("已选 {sel_count} 项"),
                                        &format!("{sel_count} selected"),
                                    )),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(l(
                                        &format!("预计腾出 {}", fmt_bytes(sel_bytes)),
                                        &format!("frees about {}", fmt_bytes(sel_bytes)),
                                    )),
                            ),
                    )
                    .child(
                        Button::new("ss-clean-now")
                            .primary()
                            .rounded(px(999.))
                            .label(l("清理…", "Clean Up…"))
                            .disabled(sel_count == 0 || cleaning || loading)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.model.update(cx, |m, cx| m.confirm_system_scan_clean(cx));
                            })),
                    ),
            )
    }
}
