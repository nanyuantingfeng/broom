//! Clean Up, full window: a vector segmented circular progress ring that fills item by item,
//! the space freed so far in the center, and every item with its live status.

use std::f32::consts::{FRAC_PI_2, TAU};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Disableable as _, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{bytes as fmt_bytes, l, tilde};

use crate::app_model::{AppModel, CleanRun, Row, RowState};
use crate::views::components::{
    big_number_bytes, card_surface, glass_hairline_color, icon_px, recessed_well, tabular_div,
};

pub struct CleanRunView {
    pub model: Entity<AppModel>,
    should_move_window: bool,
}

impl CleanRunView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        CleanRunView {
            model,
            should_move_window: false,
        }
    }

    fn title(run: &CleanRun) -> String {
        if !run.finished() {
            return run
                .current()
                .map(|r| {
                    l(
                        &format!("正在清理「{}」", r.item.label),
                        &format!("Cleaning “{}”", r.item.label),
                    )
                })
                .unwrap_or_else(|| l("正在准备…", "Getting ready…"));
        }
        if run.done() == 0 {
            return l("什么都没清理", "Nothing was cleaned");
        }
        if run.not_run() > 0 || run.interrupted {
            return l("已停止", "Stopped");
        }
        if run.failed() > 0 {
            return l(
                &format!("清理完成，有 {} 项没清掉", run.failed()),
                &format!("Done, but {} failed", run.failed()),
            );
        }
        l("清理完成", "All clean")
    }

    fn subtitle(run: &CleanRun) -> String {
        let Some(end) = run.finished_at else {
            let n = (run.settled() + 1).min(run.rows.len());
            let mut s = l(
                &format!("第 {} 项，共 {} 项", n, run.rows.len()),
                &format!("Item {} of {}", n, run.rows.len()),
            );
            if let Some(d) = &run.disk_name {
                s.push_str(&l(&format!(" · 「{d}」"), &format!(" · “{d}”")));
            }
            if run.stopping() {
                s.push_str(&l(" · 正在停下", " · stopping"));
            }
            return s;
        };
        let mut parts = vec![l(
            &format!("完成 {} 项", run.done()),
            &format!("{} done", run.done()),
        )];
        if run.failed() > 0 {
            parts.push(l(
                &format!("{} 项没清掉", run.failed()),
                &format!("{} failed", run.failed()),
            ));
        }
        if run.skipped() > 0 {
            parts.push(l(
                &format!("{} 项跳过", run.skipped()),
                &format!("{} skipped", run.skipped()),
            ));
        }
        if run.not_run() > 0 {
            parts.push(l(
                &format!("{} 项没运行", run.not_run()),
                &format!("{} not run", run.not_run()),
            ));
        }
        let s = (end - run.started).max(1.).round() as i64;
        parts.push(if s < 60 {
            l(&format!("用时 {s} 秒"), &format!("took {s} s"))
        } else {
            l(
                &format!("用时 {} 分 {} 秒", s / 60, s % 60),
                &format!("took {} min {} s", s / 60, s % 60),
            )
        });
        parts.join(&l("，", ", "))
    }
}

impl Render for CleanRunView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(run) = self.model.read(cx).clean_run.clone() else {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .text_sm()
                        .child(l("没有进行中的清理", "No run in progress")),
                );
        };
        let finished = run.finished();
        let stopping = !finished && run.stopping();
        let button_label = if finished {
            l("完成", "Done")
        } else if stopping {
            l("正在停止…", "Stopping…")
        } else {
            l("停止", "Stop")
        };

        let ring = progress_ring(&run, cx);
        let rows: Vec<AnyElement> = run.rows.iter().map(|r| row_view(r, cx)).collect();

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(transparent_black())
            // Unified transparent drag strip so traffic lights stay usable during cleanup.
            .child(
                div()
                    .id("clean-run-titlebar")
                    .h(px(46.))
                    .w_full()
                    .flex_shrink_0()
                    .window_control_area(WindowControlArea::Drag)
                    .on_click(|ev, window, _| {
                        if ev.click_count() == 2 {
                            window.titlebar_double_click();
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, _| {
                            this.should_move_window = !window.default_prevented();
                        }),
                    )
                    .on_mouse_down_out(cx.listener(|this, _, _, _| {
                        this.should_move_window = false;
                    }))
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| {
                            this.should_move_window = false;
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                        if ev.pressed_button != Some(MouseButton::Left) {
                            this.should_move_window = false;
                            return;
                        }
                        if this.should_move_window {
                            this.should_move_window = false;
                            cx.stop_active_drag(window);
                            window.start_window_move();
                        }
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .px(px(40.))
                    .pb(px(32.))
                    .child(ring)
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(5.))
                            .mt(px(22.))
                            .child(
                                div()
                                    .text_xl()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(Self::title(&run)),
                            )
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(Self::subtitle(&run)),
                            )
                            .when(finished && run.trashed() > 0, |d| {
                                d.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .mt(px(4.))
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(icon_px(
                                            IconName::Trash,
                                            px(13.),
                                            cx.theme().muted_foreground,
                                        ))
                                        .child(l(
                                            &format!(
                                                "移到废纸篓的约 {} 要清空废纸篓后才会腾出来",
                                                fmt_bytes(run.trashed())
                                            ),
                                            &format!(
                                                "About {} moved to the Trash comes back when you empty it",
                                                fmt_bytes(run.trashed())
                                            ),
                                        )),
                                )
                            }),
                    )
                    .child(
                        card_surface(cx)
                            .mt(px(22.))
                            .max_w(px(600.))
                            .w_full()
                            .rounded(px(crate::views::components::RADIUS_CARD))
                            .p(px(10.))
                            .child(
                                recessed_well(cx).overflow_hidden().child(
                                    div()
                                        .max_h(px(290.))
                                        .w_full()
                                        .overflow_y_scrollbar()
                                        .id("run-scroll")
                                        .child(
                                            div()
                                                .w_full()
                                                .flex()
                                                .flex_col()
                                                .py(px(4.))
                                                .children(rows),
                                        ),
                                ),
                            ),
                    )
                    .child(
                        div().mt(px(22.)).child(
                            Button::new("clean-run-action")
                                .rounded(px(999.))
                                .label(button_label)
                                .when(finished, |b| b.primary())
                                .when(!finished, |b| b.outline())
                                .disabled(stopping)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if finished {
                                        this.model.update(cx, |m, cx| m.close_clean_run(cx));
                                    } else {
                                        this.model.update(cx, |m, cx| m.stop_clean(cx));
                                    }
                                })),
                        ),
                    ),
            )
    }
}

/// Vector circular segmented progress ring painted via GPUI canvas, matching the native ring aesthetic.
fn progress_ring(run: &CleanRun, cx: &App) -> impl IntoElement {
    let ring_size = px(228.);
    let stroke_w = px(12.);
    let sizes: Vec<u64> = run.rows.iter().map(|r| r.item.estimate).collect();
    let arcs = arc_ranges(&sizes);
    let dark = cx.theme().mode.is_dark();
    let track_color: Hsla = if dark {
        rgb(0xffffff).opacity(0.08).into()
    } else {
        rgb(0x000000).opacity(0.07).into()
    };
    let glow_tint: Rgba = if run.finished() {
        if run.failed() > 0 {
            rgb(0xff9f0a)
        } else {
            rgb(0x30d158)
        }
    } else {
        run.current().map(|r| r.color).unwrap_or(rgb(0x0a84ff))
    };

    let arc_data: Vec<(f32, f32, Option<Hsla>)> = run
        .rows
        .iter()
        .zip(&arcs)
        .map(|(r, &(lo, hi))| {
            let color: Option<Hsla> = match r.state {
                RowState::Done => Some(r.color.into()),
                RowState::Running => Some(r.color.opacity(0.45).into()),
                RowState::Failed(_) | RowState::Skipped(_) => {
                    Some(cx.theme().muted_foreground.opacity(0.35))
                }
                RowState::Waiting | RowState::NotRun => None,
            };
            (lo as f32, hi as f32, color)
        })
        .collect();

    let ring_canvas = canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let center = point(
                bounds.origin.x + bounds.size.width * 0.5,
                bounds.origin.y + bounds.size.height * 0.5,
            );
            let radius = (bounds.size.width.min(bounds.size.height).as_f32() * 0.5)
                - stroke_w.as_f32() * 0.6;
            if radius <= 4.0 {
                return;
            }

            // Soft concentric ambient halo behind the ring.
            for (scale, alpha) in [(1.45_f32, 0.045_f32), (1.22, 0.065), (1.05, 0.08)] {
                let hr = px(radius * scale);
                let halo = Bounds::centered_at(center, size(hr * 2., hr * 2.));
                window.paint_quad(
                    fill(
                        halo,
                        glow_tint.opacity(if dark { alpha * 1.4 } else { alpha }),
                    )
                    .corner_radii(hr),
                );
            }

            // Full circle track.
            paint_arc(window, center, radius, 0.0, 1.0, stroke_w, track_color);

            // Individual item segments.
            for &(lo, hi, color) in &arc_data {
                if let Some(c) = color {
                    paint_arc(window, center, radius, lo, hi, stroke_w, c);
                }
            }
        },
    )
    .size(ring_size);

    let finished = run.finished();
    let failed = run.failed() > 0;

    div()
        .relative()
        .size(ring_size)
        .flex()
        .items_center()
        .justify_center()
        .child(ring_canvas)
        .child(
            div()
                .absolute()
                .inset_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(3.))
                .when(finished, |d| {
                    d.child(icon_px(
                        if failed {
                            IconName::TriangleAlert
                        } else {
                            IconName::CircleCheck
                        },
                        px(24.),
                        if failed {
                            rgb(0xff9f0a).into()
                        } else {
                            rgb(0x30d158).into()
                        },
                    ))
                })
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(if finished {
                            l("腾出了", "Freed")
                        } else {
                            l("已腾出", "Freed so far")
                        }),
                )
                .child(big_number_bytes(run.freed(), px(36.), cx))
                .child(
                    tabular_div()
                        .text_size(px(11.))
                        .text_color(cx.theme().muted_foreground.opacity(0.8))
                        .child(l(
                            &format!("预计约 {}", fmt_bytes(run.estimate)),
                            &format!("about {} expected", fmt_bytes(run.estimate)),
                        )),
                ),
        )
}

fn paint_arc(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    start_frac: f32,
    end_frac: f32,
    width: Pixels,
    color: Hsla,
) {
    let span = (end_frac - start_frac).clamp(0.0, 1.0);
    if span <= 0.0005 {
        return;
    }
    let steps = ((span * 96.0).ceil() as usize).max(4);
    let mut pb = PathBuilder::stroke(width);
    for i in 0..=steps {
        let t = start_frac + span * (i as f32 / steps as f32);
        let angle = t * TAU - FRAC_PI_2;
        let pt = point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        );
        if i == 0 {
            pb.move_to(pt);
        } else {
            pb.line_to(pt);
        }
    }
    if span >= 0.999 {
        pb.close();
    }
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

/// Where each item's arc starts and ends as fractions of `[0, 1]`, with tiny gaps between items.
fn arc_ranges(sizes: &[u64]) -> Vec<(f64, f64)> {
    if sizes.is_empty() {
        return Vec::new();
    }
    let floor = sizes.iter().sum::<u64>().max(1) as f64 / (sizes.len() as f64 * 4.);
    let w: Vec<f64> = sizes.iter().map(|&s| (s as f64).max(floor)).collect();
    let sum: f64 = w.iter().sum();
    let shortest = w.iter().copied().fold(f64::INFINITY, f64::min) / sum;
    let gap = if sizes.len() > 1 {
        0.005_f64.min(shortest * 0.28)
    } else {
        0.0
    };
    let mut out = Vec::new();
    let mut a = 0.;
    for &x in &w {
        let len = x / sum;
        out.push((a + gap * 0.5, (a + len - gap * 0.5).max(a + gap * 0.5)));
        a += len;
    }
    out
}

fn row_view(r: &Row, cx: &App) -> AnyElement {
    let dim = matches!(r.state, RowState::Waiting | RowState::NotRun);
    let indicator: AnyElement = match &r.state {
        RowState::Waiting | RowState::NotRun => div()
            .size(px(16.))
            .rounded_full()
            .border_1()
            .border_color(cx.theme().muted_foreground.opacity(0.45))
            .into_any_element(),
        RowState::Running => Spinner::new()
            .with_size(Size::XSmall)
            .color(r.color.into())
            .into_any_element(),
        RowState::Done => div()
            .size(px(16.))
            .rounded_full()
            .bg(r.color)
            .flex()
            .items_center()
            .justify_center()
            .child(icon_px(IconName::Check, px(10.), white()))
            .into_any_element(),
        RowState::Skipped(_) => div()
            .size(px(16.))
            .rounded_full()
            .bg(cx.theme().muted_foreground.opacity(0.25))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(7.))
                    .h(px(1.5))
                    .rounded_full()
                    .bg(cx.theme().muted_foreground),
            )
            .into_any_element(),
        RowState::Failed(_) => {
            icon_px(IconName::CircleX, px(16.), cx.theme().danger).into_any_element()
        }
    };

    let where_ = r
        .item
        .path
        .as_ref()
        .map(|p| tilde(p))
        .or_else(|| r.group.clone());

    div()
        .id(ElementId::Name(format!("run-row-{}", r.id()).into()))
        .flex()
        .items_start()
        .gap(px(12.))
        .px(px(16.))
        .py(px(9.))
        .border_b_1()
        .border_color(glass_hairline_color(cx))
        .opacity(if dim { 0.5 } else { 1.0 })
        .child(
            div()
                .mt(px(2.))
                .size(px(18.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(indicator),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .items_baseline()
                        .overflow_hidden()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .whitespace_nowrap()
                                .child(r.item.label.clone()),
                        )
                        .when_some(where_, |d, w| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(w),
                            )
                        }),
                )
                .when_some(
                    r.note
                        .clone()
                        .filter(|_| matches!(r.state, RowState::Running)),
                    |d, n| d.child(div().text_xs().text_color(cx.theme().primary).child(n)),
                )
                .when_some(r.state.message().map(|m| m.to_string()), |d, why| {
                    d.child(
                        div()
                            .text_xs()
                            .text_color(if matches!(r.state, RowState::Failed(_)) {
                                cx.theme().danger
                            } else {
                                cx.theme().muted_foreground
                            })
                            .child(why),
                    )
                }),
        )
        .child(
            tabular_div()
                .text_sm()
                .text_color(cx.theme().muted_foreground)
                .flex_shrink_0()
                .child(fmt_bytes(r.item.estimate)),
        )
        .into_any_element()
}
