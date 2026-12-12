//! One external disk: capacity bar, List/Map segmented switcher, collapsible project & render-frame
//! groups, persistent TreemapView, and a wired SelectionBar for that volume.

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Disableable as _, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{ago, bytes as fmt_bytes, count as fmt_count, l, now, tilde};
use disk_core::model::{ReclaimItem, Thing, ThingKind, Tier};

use crate::app_model::{AppModel, Phase, kind_color};
use crate::external_disk::ExternalDisk;
use crate::views::components::{
    Segment, amount, big_number_bytes, capacity_bar, glass_border_color, glass_toolbar_bg, icon_px,
    legend, selected_items_list, tier_badge,
};
use crate::views::treemap::TreemapView;

pub struct ExternalDiskView {
    pub model: Entity<AppModel>,
    pub disk: Entity<ExternalDisk>,
    expanded: HashSet<String>,
    show_selected_drawer: bool,
    treemap: Option<Entity<TreemapView>>,
}

impl ExternalDiskView {
    pub fn new(
        model: Entity<AppModel>,
        disk: Entity<ExternalDisk>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        cx.observe(&disk, |_, _, cx| cx.notify()).detach();
        let expanded = disk
            .read(cx)
            .things()
            .iter()
            .take(3)
            .map(|t| t.id.clone())
            .collect();
        ExternalDiskView {
            model,
            disk,
            expanded,
            show_selected_drawer: false,
            treemap: None,
        }
    }

    fn segments(&self, cx: &App) -> Vec<Segment> {
        let d = self.disk.read(cx);
        let project = d.occupied(ThingKind::Project);
        let media = d.occupied(ThingKind::Media);
        let used = d.volume.used();
        let other = used.saturating_sub(project + media);
        let other_color = if cx.theme().mode.is_dark() {
            rgb(0x48484a)
        } else {
            rgb(0xbec2c8)
        };
        vec![
            Segment {
                title: ThingKind::Project.title(),
                bytes: project,
                color: kind_color(ThingKind::Project),
            },
            Segment {
                title: ThingKind::Media.title(),
                bytes: media,
                color: kind_color(ThingKind::Media),
            },
            Segment {
                title: l("其他", "Other"),
                bytes: other,
                color: other_color,
            },
        ]
    }

    fn thing_row(
        &self,
        t: &Thing,
        selection: &HashSet<String>,
        demo: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = self.expanded.contains(&t.id);
        let selectable: Vec<&ReclaimItem> =
            t.items.iter().filter(|i| i.tier < Tier::Guide).collect();
        let selected_count = selectable
            .iter()
            .filter(|i| selection.contains(&i.id))
            .count();
        let all_selected = !selectable.is_empty() && selected_count == selectable.len();
        let some_selected = selected_count > 0 && selected_count < selectable.len();
        let color = kind_color(t.kind);
        let ids: Vec<String> = selectable.iter().map(|i| i.id.clone()).collect();

        let subtitle = {
            let mut parts: Vec<String> = Vec::new();
            if let Some(d) = t.last_active {
                parts.push(format!(
                    "{} {}{}",
                    l("活跃于", "active"),
                    ago(Some(d), now()),
                    t.activity_source
                        .as_ref()
                        .map(|s| format!(" · {s}"))
                        .unwrap_or_default()
                ));
            }
            if let Some(p) = &t.path {
                parts.push(tilde(p));
            }
            parts.join("  ·  ")
        };

        let id_expand = t.id.clone();
        let ids_click = ids.clone();
        let reveal_path = t.path.clone().filter(|_| !demo);

        let header = div()
            .id(ElementId::Name(format!("ext-t-{}", t.id).into()))
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(6.))
            .py(px(10.))
            .rounded(px(10.))
            .cursor_pointer()
            .hover(|d| d.bg(cx.theme().muted.opacity(0.5)))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.expanded.contains(&id_expand) {
                    this.expanded.remove(&id_expand);
                } else {
                    this.expanded.insert(id_expand.clone());
                }
                cx.notify();
            }))
            .child(icon_px(
                if expanded {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                },
                px(14.),
                cx.theme().muted_foreground.opacity(0.75),
            ))
            .child(
                div()
                    .id(ElementId::Name(format!("ext-g-{}", t.id).into()))
                    .size(px(19.))
                    .flex_shrink_0()
                    .rounded_full()
                    .cursor_pointer()
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(all_selected || some_selected, |d| d.bg(color))
                    .when(!all_selected && !some_selected, |d| {
                        d.border_1()
                            .border_color(cx.theme().muted_foreground.opacity(0.45))
                    })
                    .when(all_selected, |d| {
                        d.child(icon_px(IconName::Check, px(11.), white()))
                    })
                    .when(some_selected, |d| {
                        d.child(div().w(px(8.)).h(px(2.)).rounded_full().bg(white()))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.model.update(cx, |m, cx| {
                            m.set_selected(&ids_click, !all_selected, cx);
                        });
                    })),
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
                            .gap(px(8.))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(t.title.clone()),
                            )
                            .when_some(t.detail.clone(), |d, pill| {
                                d.child(
                                    div()
                                        .text_size(px(11.))
                                        .line_height(px(15.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .px(px(7.))
                                        .py(px(1.))
                                        .rounded_full()
                                        .bg(rgb(0x5e5ce6).opacity(0.14))
                                        .text_color(rgb(0x5e5ce6))
                                        .flex_shrink_0()
                                        .child(pill),
                                )
                            }),
                    )
                    .when(!subtitle.is_empty(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(subtitle),
                        )
                    }),
            )
            .when_some(reveal_path, |d, p| {
                d.child(
                    div()
                        .id(ElementId::Name(format!("ext-rev-{}", t.id).into()))
                        .size(px(26.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .opacity(0.55)
                        .hover(|d| d.opacity(1.0).bg(cx.theme().accent))
                        .child(icon_px(
                            IconName::FolderOpen,
                            px(14.),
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
                    .flex()
                    .flex_col()
                    .items_end()
                    .flex_shrink_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(fmt_bytes(t.reclaimable())),
                    )
                    .when(t.bytes != t.reclaimable(), |d| {
                        d.child(
                            div()
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground)
                                .child(l(
                                    &format!("占用 {}", fmt_bytes(t.bytes)),
                                    &format!("uses {}", fmt_bytes(t.bytes)),
                                )),
                        )
                    }),
            );

        let items: Vec<AnyElement> = if expanded {
            t.items
                .iter()
                .map(|i| self.item_row(i, selection, demo, cx))
                .collect()
        } else {
            Vec::new()
        };

        div()
            .flex()
            .flex_col()
            .pb(if expanded { px(6.) } else { px(0.) })
            .border_b_1()
            .border_color(cx.theme().border.opacity(0.65))
            .child(header)
            .children(items)
            .into_any_element()
    }

    fn item_row(
        &self,
        item: &ReclaimItem,
        selection: &HashSet<String>,
        demo: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let checked = selection.contains(&item.id);
        let item_click = item.clone();
        let restore = item
            .restore
            .as_ref()
            .map(|r| format!("{}{r}", l(" · 恢复：", " · restore: ")))
            .unwrap_or_default();
        let reveal_path = item.path.clone().filter(|_| !demo);

        div()
            .id(ElementId::Name(format!("ext-i-{}", item.id).into()))
            .flex()
            .items_start()
            .gap(px(10.))
            .pl(px(52.))
            .pr(px(6.))
            .py(px(7.))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(|d| d.bg(cx.theme().muted.opacity(0.45)))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.model.update(cx, |m, cx| m.toggle(&item_click, cx));
            }))
            .child(
                div()
                    .mt(px(2.))
                    .size(px(16.))
                    .flex_shrink_0()
                    .rounded(px(4.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(checked, |d| {
                        d.bg(cx.theme().primary).child(icon_px(
                            IconName::Check,
                            px(11.),
                            cx.theme().primary_foreground,
                        ))
                    })
                    .when(!checked, |d| {
                        d.border_1()
                            .border_color(cx.theme().muted_foreground.opacity(0.45))
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(item.label.clone()),
                            )
                            .child(tier_badge(item.tier)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{}{restore}", item.reason)),
                    )
                    .when_some(item.path.clone(), |d, p| {
                        d.child(
                            div()
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground.opacity(0.75))
                                .truncate()
                                .child(tilde(&p)),
                        )
                    }),
            )
            .when_some(reveal_path, |d, p| {
                d.child(
                    div()
                        .id(ElementId::Name(format!("ext-irev-{}", item.id).into()))
                        .size(px(24.))
                        .rounded(px(6.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .opacity(0.45)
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
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .flex_shrink_0()
                    .child(amount(item)),
            )
            .into_any_element()
    }
}

impl Render for ExternalDiskView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (
            reclaimable,
            total,
            free,
            disk_busy,
            disk_phase,
            scanned_files,
            created_at,
            all_things,
        ) = {
            let d = self.disk.read(cx);
            (
                d.reclaimable(),
                d.volume.total,
                d.volume.free,
                d.is_busy(),
                d.phase.clone(),
                d.scanned_files,
                d.report.as_ref().map(|r| r.created_at),
                d.things(),
            )
        };
        let (show_map, selection, plan, demo, model_phase) = {
            let m = self.model.read(cx);
            (
                m.show_disk_map,
                m.selection.clone(),
                m.plan_for(self.disk.read(cx)),
                m.is_demo(),
                m.phase.clone(),
            )
        };
        let segments = self.segments(cx);

        let wait_reason = if disk_busy {
            Some(l(
                "正在更新外接盘的扫描结果，完成后可清理",
                "Updating the external disk scan. Cleanup will be available when it finishes.",
            ))
        } else if matches!(model_phase, Phase::Cleaning { .. }) {
            Some(l(
                "请等待当前清理结束",
                "Waiting for the current cleanup to finish.",
            ))
        } else {
            None
        };

        let body: AnyElement = if show_map {
            let tm = self
                .treemap
                .get_or_insert_with(|| {
                    let model = self.model.clone();
                    let disk = self.disk.clone();
                    cx.new(|cx| TreemapView::new(model, Some(disk), cx))
                })
                .clone();
            div().flex_1().min_h_0().child(tm).into_any_element()
        } else {
            let mut rows: Vec<AnyElement> = Vec::new();
            let listed_things: Vec<&Thing> = all_things
                .iter()
                .filter(|t| matches!(t.kind, ThingKind::Project | ThingKind::Media))
                .collect();
            if !listed_things.is_empty() {
                let dark_bar = cx.theme().mode.is_dark();
                let all_sel: Vec<&ReclaimItem> = listed_things
                    .iter()
                    .flat_map(|t| t.items.iter())
                    .filter(|i| i.tier < Tier::Guide)
                    .collect();
                let all_ids: Vec<String> = all_sel.iter().map(|i| i.id.clone()).collect();
                let sel_in_disk = all_sel.iter().filter(|i| selection.contains(&i.id)).count();
                let all_selected = !all_ids.is_empty() && sel_in_disk == all_ids.len();
                let some_selected = sel_in_disk > 0 && !all_selected;

                let pre_ids: Vec<String> = all_sel
                    .iter()
                    .filter(|i| i.preselected)
                    .map(|i| i.id.clone())
                    .collect();
                let non_pre_ids: Vec<String> = all_sel
                    .iter()
                    .filter(|i| !i.preselected)
                    .map(|i| i.id.clone())
                    .collect();
                let to_sel: Vec<String> = all_ids
                    .iter()
                    .filter(|id| !selection.contains(id.as_str()))
                    .cloned()
                    .collect();
                let to_desel: Vec<String> = all_ids
                    .iter()
                    .filter(|id| selection.contains(id.as_str()))
                    .cloned()
                    .collect();
                let thing_ids: Vec<String> = listed_things.iter().map(|t| t.id.clone()).collect();
                let all_expanded = thing_ids.iter().all(|id| self.expanded.contains(id));

                let ids_toggle = all_ids.clone();
                let ids_clear = all_ids.clone();
                let fg = cx.theme().foreground;
                let chip_hover = if dark_bar {
                    white().opacity(0.07)
                } else {
                    black().opacity(0.05)
                };

                let mut left_btns: Vec<AnyElement> = Vec::new();
                if !all_ids.is_empty() {
                    left_btns.push(
                        div()
                            .id("ext-batch-all")
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(px(7.))
                            .cursor_pointer()
                            .hover(move |d| d.bg(chip_hover))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.model.update(cx, |m, cx| {
                                    m.set_selected(&ids_toggle, !all_selected, cx);
                                });
                            }))
                            .child(
                                div()
                                    .size(px(16.))
                                    .rounded_full()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(all_selected || some_selected, |d| {
                                        d.bg(cx.theme().primary)
                                    })
                                    .when(!all_selected && !some_selected, |d| {
                                        d.border_1()
                                            .border_color(cx.theme().muted_foreground.opacity(0.5))
                                    })
                                    .when(all_selected, |d| {
                                        d.child(icon_px(IconName::Check, px(10.), white()))
                                    })
                                    .when(some_selected, |d| {
                                        d.child(
                                            div().w(px(7.)).h(px(2.)).rounded_full().bg(white()),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(cx.theme().foreground)
                                    .child(if all_selected {
                                        l("取消全选", "Deselect All")
                                    } else {
                                        l(
                                            &format!("全选 ({})", all_ids.len()),
                                            &format!("Select All ({})", all_ids.len()),
                                        )
                                    }),
                            )
                            .into_any_element(),
                    );
                    if !pre_ids.is_empty() {
                        let is_safe = pre_ids.iter().all(|id| selection.contains(id))
                            && non_pre_ids.iter().all(|id| !selection.contains(id));
                        left_btns.push(
                            div()
                                .id("ext-batch-safe")
                                .px(px(9.))
                                .py(px(4.))
                                .rounded(px(7.))
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .cursor_pointer()
                                .when(is_safe, |d| {
                                    d.bg(cx.theme().primary.opacity(if dark_bar {
                                        0.22
                                    } else {
                                        0.13
                                    }))
                                    .text_color(cx.theme().primary)
                                })
                                .when(!is_safe, |d| {
                                    d.text_color(cx.theme().muted_foreground)
                                        .hover(move |d| d.text_color(fg).bg(chip_hover))
                                })
                                .child(l("仅选推荐", "Safe Only"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.model.update(cx, |m, cx| {
                                        m.apply_selection_batch(&pre_ids, &non_pre_ids, cx);
                                    });
                                }))
                                .into_any_element(),
                        );
                    }
                    left_btns.push(
                        div()
                            .id("ext-batch-invert")
                            .px(px(9.))
                            .py(px(4.))
                            .rounded(px(7.))
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .cursor_pointer()
                            .hover(move |d| d.text_color(fg).bg(chip_hover))
                            .child(l("反选", "Invert"))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.model.update(cx, |m, cx| {
                                    m.apply_selection_batch(&to_sel, &to_desel, cx);
                                });
                            }))
                            .into_any_element(),
                    );
                    if sel_in_disk > 0 {
                        left_btns.push(
                            div()
                                .id("ext-batch-clear")
                                .px(px(9.))
                                .py(px(4.))
                                .rounded(px(7.))
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().muted_foreground)
                                .cursor_pointer()
                                .hover(move |d| d.text_color(fg).bg(chip_hover))
                                .child(l("清空本盘", "Clear"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.model
                                        .update(cx, |m, cx| m.set_selected(&ids_clear, false, cx));
                                }))
                                .into_any_element(),
                        );
                    }
                }

                rows.push(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .px(px(10.))
                        .py(px(6.))
                        .mt(px(4.))
                        .rounded(px(10.))
                        .bg(if dark_bar {
                            rgb(0x252935).opacity(0.55)
                        } else {
                            rgb(0xffffff).opacity(0.62)
                        })
                        .border_1()
                        .border_color(glass_border_color(cx))
                        .child(div().flex().items_center().gap(px(4.)).children(left_btns))
                        .child(
                            div()
                                .id("ext-batch-expand")
                                .px(px(9.))
                                .py(px(4.))
                                .rounded(px(7.))
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().muted_foreground)
                                .cursor_pointer()
                                .hover(move |d| d.text_color(fg).bg(chip_hover))
                                .child(if all_expanded {
                                    l("全部收起", "Collapse All")
                                } else {
                                    l("全部展开", "Expand All")
                                })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if all_expanded {
                                        for id in &thing_ids {
                                            this.expanded.remove(id);
                                        }
                                    } else {
                                        for id in &thing_ids {
                                            this.expanded.insert(id.clone());
                                        }
                                    }
                                    cx.notify();
                                })),
                        )
                        .into_any_element(),
                );
            }
            for kind in [ThingKind::Project, ThingKind::Media] {
                let mut things: Vec<Thing> = all_things
                    .iter()
                    .filter(|t| t.kind == kind)
                    .cloned()
                    .collect();
                things.sort_by_key(|t| std::cmp::Reverse(t.reclaimable()));
                if !things.is_empty() {
                    rows.push(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .pt(px(14.))
                            .pb(px(4.))
                            .child(kind.title())
                            .into_any_element(),
                    );
                    for t in &things {
                        rows.push(self.thing_row(t, &selection, demo, cx));
                    }
                }
            }
            if rows.is_empty() {
                rows.push(
                    div()
                        .py(px(48.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .when(disk_busy, |d| {
                            d.child(Spinner::new().with_size(Size::Medium).color(cx.theme().primary))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(match &disk_phase {
                                            Phase::Recognizing(s) => s.clone(),
                                            _ => l(
                                                &format!("正在扫描 {} 个文件…", fmt_count(scanned_files as i64)),
                                                &format!("Scanning {} files…", fmt_count(scanned_files as i64)),
                                            ),
                                        }),
                                )
                        })
                        .when(!disk_busy, |d| {
                            d.child(icon_px(
                                IconName::HardDrive,
                                px(28.),
                                cx.theme().muted_foreground.opacity(0.55),
                            ))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(l(
                                        "这块外接磁盘上没有发现可清理的项目产物或渲染帧",
                                        "No rebuildable project output or render frames found on this disk",
                                    )),
                            )
                        })
                        .into_any_element(),
                );
            }
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_y_scrollbar()
                .id("edisk-scroll")
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .max_w(px(1080.))
                        .px(px(32.))
                        .pb(px(32.))
                        .children(rows),
                )
                .into_any_element()
        };

        let sel_count = plan.items.len();
        let show_drawer = self.show_selected_drawer && sel_count > 0 && !show_map;

        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            // Top summary header + capacity bar + segmented List/Map switcher.
            .child(
                div()
                    .flex_shrink_0()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .max_w(px(1080.))
                    .w_full()
                    .px(px(32.))
                    .pt(px(22.))
                    .pb(px(12.))
                    .child(
                        div()
                            .flex()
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
                                            .text_sm()
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().muted_foreground)
                                            .child(l("可以腾出", "Reclaimable")),
                                    )
                                    .child(big_number_bytes(reclaimable, px(44.), cx)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .gap(px(3.))
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(l(
                                        &format!("磁盘 {}", fmt_bytes(total)),
                                        &format!("Disk {}", fmt_bytes(total)),
                                    ))
                                    .child(l(
                                        &format!("可用 {}", fmt_bytes(free)),
                                        &format!("Free {}", fmt_bytes(free)),
                                    ))
                                    .when_some(created_at, |d, ts| {
                                        d.child(l(
                                            &format!("{}扫描", ago(Some(ts), now())),
                                            &format!("scanned {}", ago(Some(ts), now())),
                                        ))
                                    }),
                            ),
                    )
                    .child(capacity_bar(&segments, total, px(14.), cx))
                    .child(legend(&segments, free, cx))
                    // Segmented control: Reclaimable List | Map
                    .child(
                        div().pt(px(4.)).flex().items_center().child(
                            div()
                                .flex()
                                .items_center()
                                .p(px(3.))
                                .rounded(px(9.))
                                .bg(cx.theme().muted)
                                .gap(px(2.))
                                .child(
                                    div()
                                        .id("ext-tab-list")
                                        .px(px(12.))
                                        .py(px(5.))
                                        .rounded(px(7.))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .cursor_pointer()
                                        .when(!show_map, |d| {
                                            d.bg(cx.theme().primary)
                                                .text_color(cx.theme().primary_foreground)
                                        })
                                        .when(show_map, |d| {
                                            d.text_color(cx.theme().muted_foreground)
                                                .hover(|d| d.text_color(cx.theme().foreground))
                                        })
                                        .child(l("可以清理", "Reclaimable"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.model
                                                .update(cx, |m, cx| m.set_show_disk_map(false, cx));
                                        })),
                                )
                                .child(
                                    div()
                                        .id("ext-tab-map")
                                        .px(px(12.))
                                        .py(px(5.))
                                        .rounded(px(7.))
                                        .text_xs()
                                        .font_weight(FontWeight::MEDIUM)
                                        .cursor_pointer()
                                        .when(show_map, |d| {
                                            d.bg(cx.theme().primary)
                                                .text_color(cx.theme().primary_foreground)
                                        })
                                        .when(!show_map, |d| {
                                            d.text_color(cx.theme().muted_foreground)
                                                .hover(|d| d.text_color(cx.theme().foreground))
                                        })
                                        .child(l("方块图", "Map"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.model
                                                .update(cx, |m, cx| m.set_show_disk_map(true, cx));
                                        })),
                                ),
                        ),
                    ),
            )
            .child(body)
            .when(show_drawer, |d| {
                let clear_disk_ids: Vec<String> = plan.items.iter().map(|i| i.id.clone()).collect();
                d.child(
                    div()
                        .border_t_1()
                        .border_color(glass_border_color(cx))
                        .bg(glass_toolbar_bg(cx))
                        .px(px(28.))
                        .py(px(12.))
                        .child(
                            div()
                                .max_w(px(1080.))
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .child(
                                            div()
                                                .text_xs()
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(cx.theme().muted_foreground)
                                                .child(l(
                                                    "已勾选的项目（点击可取消）",
                                                    "Selected items (click to untick)",
                                                )),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .items_center()
                                                .gap(px(14.))
                                                .child(
                                                    div()
                                                        .id("ext-clear-all-drawer")
                                                        .text_xs()
                                                        .text_color(cx.theme().danger)
                                                        .cursor_pointer()
                                                        .hover(|d| d.opacity(0.8))
                                                        .child(l("清空全部", "Clear All"))
                                                        .on_click(cx.listener(
                                                            move |this, _, _, cx| {
                                                                this.show_selected_drawer = false;
                                                                this.model.update(cx, |m, cx| {
                                                                    m.set_selected(
                                                                        &clear_disk_ids,
                                                                        false,
                                                                        cx,
                                                                    );
                                                                });
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .id("ext-close-drawer")
                                                        .text_xs()
                                                        .text_color(cx.theme().primary)
                                                        .cursor_pointer()
                                                        .child(l("收起", "Hide"))
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            this.show_selected_drawer = false;
                                                            cx.notify();
                                                        })),
                                                ),
                                        ),
                                )
                                .child(selected_items_list(
                                    self.model.clone(),
                                    &plan.items,
                                    &all_things,
                                    px(200.),
                                    cx,
                                )),
                        ),
                )
            })
            // Bottom SelectionBar for external disk list mode.
            .when(!show_map, |d| {
                let disk_for_clean = self.disk.clone();
                d.child(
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
                                .id("ext-sel-toggle")
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .when(sel_count > 0, |d| {
                                    d.cursor_pointer().hover(|d| d.opacity(0.8)).on_click(
                                        cx.listener(|this, _, _, cx| {
                                            this.show_selected_drawer = !this.show_selected_drawer;
                                            cx.notify();
                                        }),
                                    )
                                })
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(cx.theme().foreground)
                                        .child(l(
                                            &format!("已选 {sel_count} 项"),
                                            &format!("{sel_count} selected"),
                                        ))
                                        .when(sel_count > 0, |d| {
                                            d.child(icon_px(
                                                if show_drawer {
                                                    IconName::ChevronDown
                                                } else {
                                                    IconName::ChevronUp
                                                },
                                                px(13.),
                                                cx.theme().muted_foreground,
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(l(
                                            &format!("预计腾出 {}", fmt_bytes(plan.freed)),
                                            &format!("frees about {}", fmt_bytes(plan.freed)),
                                        )),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_3()
                                .when(sel_count > 0, |d| {
                                    d.when_some(wait_reason.clone(), |d, r| {
                                        d.child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(r),
                                        )
                                    })
                                })
                                .child(
                                    Button::new("ext-clean")
                                        .primary()
                                        .rounded(px(999.))
                                        .label(l("清理…", "Clean Up…"))
                                        .disabled(sel_count == 0 || wait_reason.is_some())
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.show_selected_drawer = false;
                                            let disk = disk_for_clean.clone();
                                            this.model.update(cx, |m, cx| {
                                                m.confirm_clean_up(Some(disk), None, cx);
                                            });
                                        })),
                                ),
                        ),
                )
            })
    }
}
