//! Shared modern desktop UI primitives: semantic icons, typography, stacked capacity bar,
//! legend, live badge, floating status pill, first-scan hero, and interactive selection list.

use gpui_kit::assets::IconName;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Icon, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{ago, bytes as fmt_bytes, count as fmt_count, l, now, tilde};
use disk_core::model::{ReclaimItem, Thing, ThingKind, Tier};

use crate::app_model::{AppModel, LiveState, Phase, Section, kind_color};

/// Crisp Lucide icon for each sidebar section.
pub fn section_icon(section: Section) -> IconName {
    match section {
        Section::Overview => IconName::Gauge,
        Section::Project => IconName::Hammer,
        Section::Media => IconName::Clapperboard,
        Section::DevCache => IconName::Package,
        Section::Model => IconName::Cpu,
        Section::LargeFiles => IconName::Weight,
        Section::Apps => IconName::AppWindowMac,
        Section::AppData => IconName::Layers,
        Section::Browsers => IconName::Hand,
        Section::Disk => IconName::LayoutGrid,
        Section::Timeline => IconName::TrendingUp,
    }
}

/// Crisp Lucide icon for each `ThingKind`.
pub fn kind_icon(kind: ThingKind) -> IconName {
    match kind {
        ThingKind::Project => IconName::Hammer,
        ThingKind::Media => IconName::Clapperboard,
        ThingKind::DevCache => IconName::Package,
        ThingKind::Model => IconName::Cpu,
        ThingKind::LargeFile => IconName::Weight,
        ThingKind::App => IconName::AppWindowMac,
        ThingKind::AppData => IconName::Layers,
        ThingKind::Browser => IconName::Hand,
        ThingKind::System => IconName::Info,
    }
}

/// Renders a Lucide SVG icon at an explicit pixel size and color.
pub fn icon_px(name: IconName, side: Pixels, color: Hsla) -> impl IntoElement {
    Icon::new(name).size(side).text_color(color).flex_shrink_0()
}

/// Liquid Glass translucent sidebar fill over macOS `NSVisualEffectView` blur.
pub fn glass_sidebar_bg(cx: &App) -> Background {
    if cx.theme().mode.is_dark() {
        linear_gradient(
            180.0,
            linear_color_stop(rgb(0x1d2029).opacity(0.56), 0.0),
            linear_color_stop(rgb(0x14161d).opacity(0.48), 1.0),
        )
    } else {
        linear_gradient(
            180.0,
            linear_color_stop(rgb(0xf7f9fe).opacity(0.54), 0.0),
            linear_color_stop(rgb(0xedf1fa).opacity(0.44), 1.0),
        )
    }
}

/// Liquid Glass translucent main content pane wash over the blurred desktop backdrop.
pub fn glass_canvas_bg(cx: &App) -> Background {
    if cx.theme().mode.is_dark() {
        linear_gradient(
            180.0,
            linear_color_stop(rgb(0x171920).opacity(0.74), 0.0),
            linear_color_stop(rgb(0x13151b).opacity(0.70), 1.0),
        )
    } else {
        linear_gradient(
            180.0,
            linear_color_stop(rgb(0xffffff).opacity(0.74), 0.0),
            linear_color_stop(rgb(0xf7f9fd).opacity(0.68), 1.0),
        )
    }
}

/// Airy frosted top titlebar glass strip.
pub fn glass_toolbar_bg(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        rgb(0x222630).opacity(0.42).into()
    } else {
        rgb(0xffffff).opacity(0.46).into()
    }
}

/// Hairline glass edge / divider that catches light softly in both themes.
pub fn glass_border_color(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        white().opacity(0.11)
    } else {
        black().opacity(0.08)
    }
}

/// Frosted Liquid Glass modal sheet surface (Clean Sheet, Alert, Force Quit, Treemap preview).
pub fn glass_modal_surface(cx: &App) -> Div {
    let dark = cx.theme().mode.is_dark();
    div()
        .bg(if dark {
            rgb(0x1d2028).opacity(0.88)
        } else {
            rgb(0xffffff).opacity(0.88)
        })
        .border_1()
        .border_color(if dark {
            white().opacity(0.14)
        } else {
            black().opacity(0.09)
        })
        .shadow_xl()
}

/// Subtle elevated Liquid Glass card surface that adapts cleanly to light and dark modes.
pub fn card_surface(cx: &App) -> Div {
    let dark = cx.theme().mode.is_dark();
    div()
        .bg(if dark {
            rgb(0x282c38).opacity(0.50)
        } else {
            rgb(0xffffff).opacity(0.62)
        })
        .border_1()
        .border_color(if dark {
            white().opacity(0.10)
        } else {
            black().opacity(0.07)
        })
        .shadow_xs()
}

/// One band of the capacity bar, in the order they are drawn.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub color: Rgba,
    pub bytes: u64,
    pub title: String,
}

/// Full startup-disk breakdown: recognized kinds, user files, applications, system, and other.
pub fn segments(m: &AppModel, cx: &App) -> Vec<Segment> {
    let mut segs = Vec::new();
    let mut known: u64 = 0;
    for k in [
        ThingKind::Project,
        ThingKind::Media,
        ThingKind::DevCache,
        ThingKind::Model,
        ThingKind::AppData,
    ] {
        let b = m.occupied(k);
        known += b;
        segs.push(Segment {
            color: kind_color(k),
            bytes: b,
            title: k.title(),
        });
    }
    if m.user_files > 0 {
        segs.push(Segment {
            color: rgb(0x34c759),
            bytes: m.user_files,
            title: l("你的文件", "Your files"),
        });
        known += m.user_files;
    }
    if m.applications > 0 {
        segs.push(Segment {
            color: rgb(0x5e5ce6),
            bytes: m.applications,
            title: l("应用程序", "Applications"),
        });
        known += m.applications;
    }
    let system = m.occupied(ThingKind::System);
    segs.push(Segment {
        color: rgb(0x8e8e93),
        bytes: system,
        title: ThingKind::System.title(),
    });
    let used = m.volume.used();
    let other = used.saturating_sub(known.saturating_add(system));
    let other_color = if cx.theme().mode.is_dark() {
        rgb(0x48484a)
    } else {
        rgb(0xbec2c8)
    };
    segs.push(Segment {
        color: other_color,
        bytes: other,
        title: l("其他", "Other"),
    });
    segs
}

/// Sleek macOS-style stacked segmented horizontal capacity bar.
pub fn capacity_bar(segs: &[Segment], total: u64, height: Pixels, cx: &App) -> impl IntoElement {
    let total_f = total.max(1) as f64;
    let visible: Vec<&Segment> = segs.iter().filter(|s| s.bytes > 0).collect();
    let track_bg = if cx.theme().mode.is_dark() {
        rgb(0xffffff).opacity(0.08)
    } else {
        rgb(0x000000).opacity(0.06)
    };
    div()
        .h(height)
        .w_full()
        .rounded(height * 0.42)
        .bg(track_bg)
        .overflow_hidden()
        .flex()
        .items_stretch()
        .gap(px(1.5))
        .children(visible.into_iter().map(|s| {
            let frac = (s.bytes as f64 / total_f).clamp(0.0, 1.0) as f32;
            div()
                .h_full()
                .w(relative(frac))
                .min_w(px(3.))
                .bg(s.color)
                .into_any_element()
        }))
}

/// Wrapping horizontal legend for the capacity bar, ending with Free space.
pub fn legend(segs: &[Segment], free: u64, cx: &App) -> impl IntoElement {
    let free_dot: Hsla = if cx.theme().mode.is_dark() {
        rgb(0xffffff).opacity(0.18).into()
    } else {
        rgb(0x000000).opacity(0.14).into()
    };
    let mut items: Vec<AnyElement> = segs
        .iter()
        .filter(|s| s.bytes > 0)
        .map(|s| legend_item(s.color.into(), s.title.clone(), s.bytes, cx))
        .collect();
    items.push(legend_item(free_dot, l("可用", "Free"), free, cx));
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(18.))
        .gap_y(px(8.))
        .children(items)
}

fn legend_item(color: Hsla, title: String, bytes: u64, cx: &App) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(div().size(px(8.)).rounded_full().bg(color).flex_shrink_0())
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(title),
        )
        .child(
            div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().foreground)
                .child(fmt_bytes(bytes)),
        )
        .into_any_element()
}

/// Iconic split metric display: large bold numeric value with smaller muted unit on the baseline.
pub fn big_number_bytes(bytes: u64, size: Pixels, cx: &App) -> impl IntoElement {
    let formatted = fmt_bytes(bytes);
    let mut parts = formatted.splitn(2, ' ');
    let num = parts.next().unwrap_or("").to_string();
    let unit = parts.next().unwrap_or("").to_string();
    div()
        .flex()
        .items_baseline()
        .gap(px(6.))
        .child(
            div()
                .text_size(size)
                .line_height(size * 1.06)
                .font_weight(FontWeight::BOLD)
                .text_color(cx.theme().foreground)
                .child(num),
        )
        .when(!unit.is_empty(), |d| {
            d.child(
                div()
                    .text_size(size * 0.40)
                    .line_height(size * 0.48)
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(cx.theme().muted_foreground)
                    .child(unit),
            )
        })
}

/// Floating pill at the bottom of the main pane while loading, scanning, or recognizing.
pub fn status_pill(m: &AppModel, cx: &App) -> Option<AnyElement> {
    let text = match &m.phase {
        Phase::Idle | Phase::Cleaning { .. } => return None,
        Phase::Loading => l("正在载入…", "Loading…"),
        Phase::Scanning { files, bytes } => l(
            &format!(
                "正在扫描 {} 个文件 · {}",
                fmt_count(*files as i64),
                fmt_bytes(*bytes)
            ),
            &format!(
                "Scanning {} files · {}",
                fmt_count(*files as i64),
                fmt_bytes(*bytes)
            ),
        ),
        Phase::Recognizing(msg) => msg.clone(),
    };
    let dark = cx.theme().mode.is_dark();
    Some(
        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(16.))
            .py(px(9.))
            .rounded_full()
            .bg(if dark {
                rgb(0x222632).opacity(0.82)
            } else {
                rgb(0xffffff).opacity(0.84)
            })
            .border_1()
            .border_color(if dark {
                white().opacity(0.14)
            } else {
                black().opacity(0.09)
            })
            .shadow_lg()
            .child(
                Spinner::new()
                    .with_size(Size::Small)
                    .color(cx.theme().primary),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().foreground)
                    .child(text),
            )
            .into_any_element(),
    )
}

/// Full-pane hero shown during the initial full-disk scan before any report exists.
pub fn first_scan_view(m: &AppModel, cx: &App) -> impl IntoElement {
    let (headline, detail, stats) = match &m.phase {
        Phase::Scanning { files, bytes } => (
            l(
                "第一次需要扫描整块磁盘",
                "The first run scans the whole disk",
            ),
            l(
                "大约一分钟。之后它跟着磁盘实时更新，打开就是最新结果。",
                "About a minute. After that it follows the disk live, so results are current whenever you open it.",
            ),
            Some((*files, *bytes)),
        ),
        Phase::Recognizing(t) => (
            l("正在识别可以清理的内容", "Recognizing what can be cleaned"),
            t.clone(),
            None,
        ),
        _ => (
            l("正在准备", "Getting ready"),
            l("正在读取磁盘索引…", "Reading the disk index…"),
            None,
        ),
    };
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_4()
        .px_8()
        .child(
            div()
                .size(px(72.))
                .rounded(px(20.))
                .bg(cx.theme().primary.opacity(0.12))
                .border_1()
                .border_color(cx.theme().primary.opacity(0.22))
                .flex()
                .items_center()
                .justify_center()
                .child(icon_px(IconName::HardDrive, px(34.), cx.theme().primary)),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(headline),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .max_w(px(460.))
                        .text_center()
                        .child(detail),
                ),
        )
        .child(
            div()
                .mt_2()
                .flex()
                .flex_col()
                .items_center()
                .gap_2()
                .when_some(stats, |d, (files, bytes)| {
                    d.child(big_number_bytes(bytes, px(38.), cx)).child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(
                                Spinner::new()
                                    .with_size(Size::XSmall)
                                    .color(cx.theme().primary),
                            )
                            .child(l(
                                &format!("{} 个文件", fmt_count(files as i64)),
                                &format!("{} files", fmt_count(files as i64)),
                            )),
                    )
                })
                .when(stats.is_none(), |d| {
                    d.child(
                        Spinner::new()
                            .with_size(Size::Medium)
                            .color(cx.theme().primary),
                    )
                }),
        )
}

/// The "live · recognized Xm ago" badge shown in the Overview header.
pub fn live_badge(m: &AppModel, cx: &App) -> impl IntoElement {
    let (label, color): (String, Hsla) = match m.live_state {
        LiveState::Live => {
            let mut s = l("实时", "Live");
            if m.refreshing {
                s.push_str(&l(" · 更新中…", " · refreshing…"));
            } else if let Some(r) = &m.report {
                s.push_str(&l(
                    &format!(" · 识别于 {}", ago(Some(r.created_at), now())),
                    &format!(" · recognized {}", ago(Some(r.created_at), now())),
                ));
            }
            (s, rgb(0x30d158).into())
        }
        LiveState::CatchingUp => (l("追上文件变化…", "Catching up…"), rgb(0xff9f0a).into()),
        LiveState::Off => (l("未跟随磁盘", "Not live"), cx.theme().muted_foreground),
    };
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .child(div().size(px(7.)).rounded_full().bg(color).flex_shrink_0())
        .child(
            div()
                .text_xs()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
}

/// Interactive list of currently ticked items, letting users review and untick right in place.
pub fn selected_items_list(
    model: Entity<AppModel>,
    items: &[ReclaimItem],
    things: &[Thing],
    max_height: Pixels,
    cx: &App,
) -> impl IntoElement {
    let mut group_map: std::collections::HashMap<&str, (&str, ThingKind)> =
        std::collections::HashMap::new();
    for t in things {
        for i in &t.items {
            group_map.insert(i.id.as_str(), (t.title.as_str(), t.kind));
        }
    }
    let rows: Vec<AnyElement> = items
        .iter()
        .map(|item| {
            let (group_name, kind) = group_map
                .get(item.id.as_str())
                .copied()
                .unwrap_or(("", ThingKind::System));
            let color = kind_color(kind);
            let sub = item
                .path
                .as_ref()
                .map(|p| tilde(p))
                .or_else(|| (!group_name.is_empty()).then(|| group_name.to_string()));
            let item_clone = item.clone();
            let model_click = model.clone();
            div()
                .id(ElementId::Name(format!("sel-row-{}", item.id).into()))
                .flex()
                .items_center()
                .gap(px(10.))
                .px_2()
                .py(px(6.))
                .rounded_lg()
                .hover(|d| d.bg(cx.theme().muted.opacity(0.6)))
                .child(
                    div()
                        .id(ElementId::Name(format!("sel-rm-{}", item.id).into()))
                        .size(px(18.))
                        .rounded(px(5.))
                        .bg(cx.theme().primary)
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .flex_shrink_0()
                        .child(icon_px(
                            IconName::Check,
                            px(12.),
                            cx.theme().primary_foreground,
                        ))
                        .on_click(move |_, _, cx| {
                            model_click.update(cx, |m, cx| m.toggle(&item_clone, cx));
                        }),
                )
                .child(div().size(px(7.)).rounded_full().bg(color).flex_shrink_0())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .items_baseline()
                        .gap_2()
                        .overflow_hidden()
                        .child(
                            div()
                                .text_sm()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .whitespace_nowrap()
                                .child(item.label.clone()),
                        )
                        .when_some(sub, |d, s| {
                            d.child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(s),
                            )
                        }),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .flex_shrink_0()
                        .child(amount(item)),
                )
                .into_any_element()
        })
        .collect();

    div()
        .max_h(max_height)
        .w_full()
        .overflow_y_scrollbar()
        .id("selected-items-scroll")
        .child(div().w_full().flex().flex_col().gap(px(2.)).children(rows))
}

/// Formatted amount for a `ReclaimItem`: record count for erased items, byte estimate otherwise.
pub fn amount(i: &ReclaimItem) -> String {
    if let Some(n) = i.records {
        return if n == 1 {
            "1 record".to_string()
        } else {
            l(
                &format!("{} 条", fmt_count(n as i64)),
                &format!("{} records", fmt_count(n as i64)),
            )
        };
    }
    if i.tier == Tier::Guide || (i.tier == Tier::Erase && i.estimate == 0) {
        return String::new();
    }
    format!(
        "{}{}",
        fmt_bytes(i.estimate),
        if i.estimate_is_lower_bound { "+" } else { "" }
    )
}

/// Colored pill badge for a `Tier`.
pub fn tier_badge(tier: Tier) -> impl IntoElement {
    let (text, color) = match tier {
        Tier::Lossless => (l("无损", "lossless"), rgb(0x30d158)),
        Tier::Regenerable => (l("可再生", "rebuildable"), rgb(0x0a84ff)),
        Tier::Yours => (l("进废纸篓", "to Trash"), rgb(0xff9f0a)),
        Tier::Erase => (l("永久清除", "erased for good"), rgb(0xff453a)),
        Tier::Guide => (l("指引", "guide"), rgb(0x30d0c0)),
    };
    div()
        .text_size(px(11.))
        .line_height(px(15.))
        .font_weight(FontWeight::MEDIUM)
        .px(px(6.))
        .py(px(1.))
        .rounded_full()
        .bg(color.opacity(0.14))
        .text_color(color)
        .flex_shrink_0()
        .child(text)
}
