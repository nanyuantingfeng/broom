//! The timeline: stacked daily usage bar chart, vector free-space line chart, and collapsible
//! per-kind daily breakdown showing what grew or shrank.

use std::collections::{BTreeSet, HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{bytes as fmt_bytes, l};
use disk_core::model::ThingKind;
use disk_core::report_store::{DayDetail, DayPoint, ThingChange};

use crate::app_model::{AppModel, kind_color};
use crate::views::components::{card_surface, icon_px};

const STACKED_KINDS: [ThingKind; 5] = [
    ThingKind::Project,
    ThingKind::Media,
    ThingKind::DevCache,
    ThingKind::Model,
    ThingKind::AppData,
];

pub struct TimelineView {
    pub model: Entity<AppModel>,
    folded: HashSet<ThingKind>,
    show_all: HashSet<ThingKind>,
}

impl TimelineView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        TimelineView {
            model,
            folded: HashSet::new(),
            show_all: HashSet::new(),
        }
    }

    fn render_stacked_chart(
        &self,
        days: &[String],
        by_day: &HashMap<&String, Vec<&DayPoint>>,
        chosen: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let day_totals: Vec<u64> = days
            .iter()
            .map(|d| {
                by_day
                    .get(d)
                    .map(|pts| {
                        pts.iter()
                            .filter(|p| STACKED_KINDS.iter().any(|k| k.as_str() == p.kind))
                            .map(|p| p.bytes)
                            .sum()
                    })
                    .unwrap_or(0)
            })
            .collect();
        let max_gb = day_totals.iter().copied().max().unwrap_or(1) as f64 / 1e9;
        let ceil_gb = nice_ceiling_gb(max_gb);
        let chart_h = 220.0_f32;
        let grid_color = cx.theme().border.opacity(0.65);

        let columns: Vec<AnyElement> = days
            .iter()
            .map(|d| {
                let is_selected = days.len() <= 1 || chosen.is_none() || chosen == Some(d.as_str());
                let opacity = if is_selected { 1.0 } else { 0.45 };
                let pts = by_day.get(d);
                // Stack from top (AppData) down to bottom (Project) in flex_col.
                let mut bands: Vec<AnyElement> = Vec::new();
                for kind in STACKED_KINDS.iter().rev() {
                    let bytes: u64 = pts
                        .map(|v| {
                            v.iter()
                                .filter(|p| p.kind == kind.as_str())
                                .map(|p| p.bytes)
                                .sum()
                        })
                        .unwrap_or(0);
                    if bytes == 0 {
                        continue;
                    }
                    let frac = ((bytes as f64 / 1e9) / ceil_gb).clamp(0.0, 1.0) as f32;
                    let bh = (chart_h * frac).max(2.0);
                    bands.push(
                        div()
                            .w_full()
                            .h(px(bh))
                            .bg(kind_color(*kind).opacity(opacity))
                            .into_any_element(),
                    );
                }
                let day_click = d.clone();
                let short_label: String = if d.len() >= 10 {
                    d[5..10].to_string()
                } else {
                    d.clone()
                };
                div()
                    .id(ElementId::Name(format!("tl-bar-{d}").into()))
                    .flex_1()
                    .min_w(px(28.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let picked = Some(day_click.clone());
                        this.model
                            .update(cx, |m, cx| m.set_timeline_day(picked, cx));
                    }))
                    .child(
                        div()
                            .w_full()
                            .max_w(px(42.))
                            .h(px(chart_h))
                            .flex()
                            .flex_col()
                            .justify_end()
                            .child(
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .rounded_t(px(5.))
                                    .overflow_hidden()
                                    .children(bands),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(if is_selected && days.len() > 1 {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if is_selected && days.len() > 1 {
                                cx.theme().foreground
                            } else {
                                cx.theme().muted_foreground
                            })
                            .child(short_label),
                    )
                    .into_any_element()
            })
            .collect();

        // 4 horizontal grid steps: 100%, 75%, 50%, 25%, 0%.
        let y_ticks = [1.0, 0.75, 0.5, 0.25, 0.0];
        let grid_overlay = div()
            .absolute()
            .inset_0()
            .h(px(chart_h))
            .flex()
            .flex_col()
            .justify_between()
            .children(
                y_ticks
                    .iter()
                    .map(|_| div().w_full().h(px(1.)).bg(grid_color).into_any_element()),
            );

        let y_axis = div()
            .w(px(44.))
            .h(px(chart_h))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .justify_between()
            .items_end()
            .children(y_ticks.iter().map(|&f| {
                let val = (ceil_gb * f).round() as u64;
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{val}"))
                    .into_any_element()
            }));

        let legend = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(16.))
            .pt(px(4.))
            .children(STACKED_KINDS.iter().map(|&k| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(div().size(px(8.)).rounded_full().bg(kind_color(k)))
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(k.title()),
                    )
                    .into_any_element()
            }));

        card_surface(cx)
            .rounded(px(16.))
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(l(
                                "点任意一天查看下方变化明细",
                                "Click any day to inspect changes below",
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child("GB"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .child(
                        div().flex_1().relative().child(grid_overlay).child(
                            div()
                                .relative()
                                .flex()
                                .items_end()
                                .gap(px(8.))
                                .px(px(6.))
                                .children(columns),
                        ),
                    )
                    .child(y_axis),
            )
            .child(legend)
            .into_any_element()
    }

    fn render_free_chart(
        &self,
        days: &[String],
        free_by_day: &HashMap<&String, u64>,
        chosen: Option<&str>,
        cx: &App,
    ) -> AnyElement {
        let points: Vec<(String, f64, bool)> = days
            .iter()
            .filter_map(|d| {
                free_by_day.get(d).map(|&b| {
                    let selected = chosen == Some(d.as_str());
                    (d.clone(), b as f64 / 1e9, selected)
                })
            })
            .collect();
        let max_gb = points.iter().map(|(_, gb, _)| *gb).fold(1.0_f64, f64::max);
        let ceil_gb = nice_ceiling_gb(max_gb);
        let chart_h = 140.0_f32;
        let line_color: Hsla = rgb(0x30d158).into();
        let area_color: Hsla = rgb(0x30d158).opacity(0.11).into();
        let grid_color: Hsla = cx.theme().border.opacity(0.65);
        let dot_bg: Hsla = cx.theme().background;

        let pts_paint = points.clone();
        let chart_canvas = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                if pts_paint.is_empty() || bounds.size.width <= px(20.) {
                    return;
                }
                let pad_x = 18.0_f32;
                let pad_y = 8.0_f32;
                let w = (bounds.size.width.as_f32() - pad_x * 2.0).max(1.0);
                let h = (bounds.size.height.as_f32() - pad_y * 2.0).max(1.0);

                // Horizontal grid lines at 0%, 33%, 66%, 100%.
                for step in 0..=3 {
                    let y = bounds.origin.y + px(pad_y + h * (step as f32 / 3.0));
                    let mut pb = PathBuilder::stroke(px(1.));
                    pb.move_to(point(bounds.origin.x, y));
                    pb.line_to(point(bounds.origin.x + bounds.size.width, y));
                    if let Ok(path) = pb.build() {
                        window.paint_path(path, grid_color);
                    }
                }

                let coords: Vec<(Point<Pixels>, bool)> = pts_paint
                    .iter()
                    .enumerate()
                    .map(|(idx, (_, gb, sel))| {
                        let x_frac = if pts_paint.len() == 1 {
                            0.5
                        } else {
                            idx as f32 / (pts_paint.len() - 1) as f32
                        };
                        let y_frac = (1.0 - (*gb / ceil_gb).clamp(0.0, 1.0)) as f32;
                        (
                            point(
                                bounds.origin.x + px(pad_x + w * x_frac),
                                bounds.origin.y + px(pad_y + h * y_frac),
                            ),
                            *sel,
                        )
                    })
                    .collect();

                // Soft area fill under the line.
                if coords.len() >= 2 {
                    let base_y = bounds.origin.y + px(pad_y + h);
                    let mut area = PathBuilder::fill();
                    area.move_to(point(coords[0].0.x, base_y));
                    for (pt, _) in &coords {
                        area.line_to(*pt);
                    }
                    if let Some((last, _)) = coords.last() {
                        area.line_to(point(last.x, base_y));
                    }
                    area.close();
                    if let Ok(path) = area.build() {
                        window.paint_path(path, area_color);
                    }

                    let mut stroke = PathBuilder::stroke(px(2.2));
                    stroke.move_to(coords[0].0);
                    for (pt, _) in coords.iter().skip(1) {
                        stroke.line_to(*pt);
                    }
                    if let Ok(path) = stroke.build() {
                        window.paint_path(path, line_color);
                    }
                }

                // Data point rings.
                for (pt, selected) in coords {
                    let r = if selected { px(5.) } else { px(3.5) };
                    let outer = Bounds::centered_at(pt, size(r * 2., r * 2.));
                    window.paint_quad(
                        fill(outer, dot_bg)
                            .corner_radii(r)
                            .border_color(line_color)
                            .border_widths(px(2.)),
                    );
                }
            },
        )
        .w_full()
        .h(px(chart_h));

        let y_ticks = [1.0, 0.667, 0.333, 0.0];
        let y_axis = div()
            .w(px(44.))
            .h(px(chart_h))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .justify_between()
            .items_end()
            .children(y_ticks.iter().map(|&f| {
                let val = (ceil_gb * f).round() as u64;
                div()
                    .text_size(px(10.5))
                    .text_color(cx.theme().muted_foreground)
                    .child(format!("{val}"))
                    .into_any_element()
            }));

        let x_labels = div()
            .flex()
            .items_center()
            .justify_between()
            .px(px(6.))
            .children(points.iter().map(|(d, _, sel)| {
                let short = if d.len() >= 10 { &d[5..10] } else { d.as_str() };
                div()
                    .text_size(px(10.5))
                    .font_weight(if *sel {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if *sel {
                        cx.theme().foreground
                    } else {
                        cx.theme().muted_foreground
                    })
                    .child(short.to_string())
                    .into_any_element()
            }));

        card_surface(cx)
            .rounded(px(16.))
            .p(px(20.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(l("可用空间", "Free space")),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().muted_foreground)
                            .child("GB"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(chart_canvas)
                            .child(x_labels),
                    )
                    .child(y_axis),
            )
            .into_any_element()
    }

    fn render_breakdown(&self, detail: &DayDetail, cx: &mut Context<Self>) -> AnyElement {
        let has_prev = detail.previous_day.is_some();
        let subtitle = match &detail.previous_day {
            Some(prev) => l(
                &format!("和 {prev} 相比，变化最大的排在前面。点上面的柱子换一天。"),
                &format!(
                    "Compared with {prev}, biggest changes first. Click a bar above to pick another day."
                ),
            ),
            None => l(
                "这是第一天的记录，还没有可以比较的日子。",
                "The first day on record, so there's nothing to compare it with yet.",
            ),
        };

        let mut groups: Vec<AnyElement> = Vec::new();
        for kind in STACKED_KINDS {
            let items: Vec<&ThingChange> = detail
                .things
                .iter()
                .filter(|c| c.kind == kind.as_str())
                .collect();
            if items.is_empty() {
                continue;
            }
            let open = !self.folded.contains(&kind);
            let show_all = self.show_all.contains(&kind);
            let shown: Vec<&ThingChange> = if show_all {
                items.clone()
            } else {
                items.iter().take(5).copied().collect()
            };
            let remaining = items.len().saturating_sub(shown.len());
            let total_bytes: u64 = items.iter().filter_map(|c| c.bytes).sum();
            let total_change: i64 = items.iter().map(|c| c.change()).sum();

            let mut section_rows: Vec<AnyElement> = vec![
                div()
                    .id(ElementId::Name(format!("tl-grp-{kind:?}").into()))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .py(px(10.))
                    .px(px(6.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(|d| d.bg(cx.theme().muted.opacity(0.5)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.folded.contains(&kind) {
                            this.folded.remove(&kind);
                        } else {
                            this.folded.insert(kind);
                        }
                        cx.notify();
                    }))
                    .child(icon_px(
                        if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        },
                        px(14.),
                        cx.theme().muted_foreground.opacity(0.75),
                    ))
                    .child(div().size(px(8.)).rounded_full().bg(kind_color(kind)))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(kind.title()),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(items.len().to_string()),
                    )
                    .child(div().flex_1())
                    .child(numbers_cols(
                        Some(total_bytes),
                        total_change,
                        false,
                        has_prev,
                        true,
                        cx,
                    ))
                    .into_any_element(),
            ];

            if open {
                for item in shown {
                    section_rows.push(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .pl(px(36.))
                            .pr(px(6.))
                            .py(px(4.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_sm()
                                    .text_color(cx.theme().foreground)
                                    .truncate()
                                    .child(item.title.clone()),
                            )
                            .child(numbers_cols(
                                item.bytes,
                                item.change(),
                                item.before.is_none(),
                                has_prev,
                                false,
                                cx,
                            ))
                            .into_any_element(),
                    );
                }
                if remaining > 0 {
                    section_rows.push(
                        div()
                            .id(ElementId::Name(format!("tl-more-{kind:?}").into()))
                            .pl(px(36.))
                            .pt(px(4.))
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().primary)
                            .cursor_pointer()
                            .child(l(
                                &format!("还有 {remaining} 个…"),
                                &format!("{remaining} more…"),
                            ))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.show_all.insert(kind);
                                cx.notify();
                            }))
                            .into_any_element(),
                    );
                }
            }

            groups.push(
                div()
                    .flex()
                    .flex_col()
                    .pb(if open { px(8.) } else { px(0.) })
                    .border_b_1()
                    .border_color(cx.theme().border.opacity(0.6))
                    .children(section_rows)
                    .into_any_element(),
            );
        }

        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(
                        div()
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(l(
                                &format!("{} 的明细", detail.day),
                                &format!("{}, thing by thing", detail.day),
                            )),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(subtitle),
                    ),
            )
            .child(div().flex().flex_col().children(groups))
            .into_any_element()
    }
}

fn numbers_cols(
    bytes: Option<u64>,
    change: i64,
    is_new: bool,
    has_prev: bool,
    bold: bool,
    cx: &App,
) -> AnyElement {
    let bytes_text = bytes.map(fmt_bytes).unwrap_or_else(|| l("已不在", "gone"));
    let delta_text = if is_new {
        l("新出现", "new")
    } else if change == 0 {
        "—".to_string()
    } else {
        format!(
            "{}{}",
            if change > 0 { "+" } else { "−" },
            fmt_bytes(change.unsigned_abs())
        )
    };
    let delta_color: Hsla = if change > 0 {
        rgb(0xff9f0a).into()
    } else if change < 0 {
        rgb(0x30d158).into()
    } else {
        cx.theme().muted_foreground
    };
    let weight = if bold {
        FontWeight::SEMIBOLD
    } else {
        FontWeight::NORMAL
    };
    div()
        .flex()
        .items_center()
        .gap(px(14.))
        .flex_shrink_0()
        .child(
            div()
                .w(px(86.))
                .text_right()
                .text_sm()
                .font_weight(weight)
                .text_color(if bytes.is_some() {
                    cx.theme().foreground
                } else {
                    cx.theme().muted_foreground
                })
                .child(bytes_text),
        )
        .when(has_prev, |d| {
            d.child(
                div()
                    .w(px(86.))
                    .text_right()
                    .text_sm()
                    .font_weight(weight)
                    .text_color(delta_color)
                    .child(delta_text),
            )
        })
        .into_any_element()
}

fn nice_ceiling_gb(max_gb: f64) -> f64 {
    if max_gb <= 10.0 {
        return 10.0;
    }
    let step = if max_gb <= 50.0 {
        10.0
    } else if max_gb <= 200.0 {
        50.0
    } else if max_gb <= 600.0 {
        100.0
    } else {
        200.0
    };
    ((max_gb / step).ceil() * step).max(step)
}

impl Render for TimelineView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (history, chosen, detail) = {
            let m = self.model.read(cx);
            let chosen = m
                .timeline_day
                .clone()
                .or_else(|| m.history.iter().map(|h| h.day.clone()).max());
            (m.history.clone(), chosen, m.day_detail.clone())
        };

        let days: Vec<String> = history
            .iter()
            .map(|h| h.day.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut by_day: HashMap<&String, Vec<&DayPoint>> = HashMap::new();
        let mut free_by_day: HashMap<&String, u64> = HashMap::new();
        for h in &history {
            by_day.entry(&h.day).or_default().push(h);
            if h.kind == "free" {
                free_by_day.insert(&h.day, h.bytes);
            }
        }

        let subtitle = if days.len() < 3 {
            let first = days.first().cloned().unwrap_or_else(|| l("今天", "today"));
            l(
                &format!("从 {first} 开始记录。每次扫描都会存一笔，过几天就能看出是谁在长。"),
                &format!(
                    "Recording since {first}. Every scan adds a point; in a few days you'll see what grows."
                ),
            )
        } else {
            l(
                "每天各类东西占用的空间。",
                "Space used by each kind, per day.",
            )
        };

        let stacked_chart = (!days.is_empty())
            .then(|| self.render_stacked_chart(&days, &by_day, chosen.as_deref(), cx));
        let free_chart = (!free_by_day.is_empty())
            .then(|| self.render_free_chart(&days, &free_by_day, chosen.as_deref(), cx));
        let breakdown = detail
            .as_ref()
            .filter(|d| !d.things.is_empty())
            .map(|d| self.render_breakdown(d, cx));

        div()
            .size_full()
            .overflow_y_scrollbar()
            .id("timeline-scroll")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(22.))
                    .max_w(px(1080.))
                    .px(px(32.))
                    .py(px(28.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(l("谁在吃磁盘", "What is eating the disk")),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(subtitle),
                            ),
                    )
                    .when_some(stacked_chart, |d, c| d.child(c))
                    .when_some(free_chart, |d, c| d.child(c))
                    .when_some(breakdown, |d, b| d.child(b)),
            )
    }
}
