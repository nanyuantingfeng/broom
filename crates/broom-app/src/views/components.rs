//! Shared modern desktop UI primitives: semantic icons, typography, stacked capacity bar,
//! legend, live badge, floating status pill, first-scan hero, and interactive selection list.

use std::sync::{Arc, LazyLock, OnceLock};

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

const MISSING_FONT_PROBE: &str = "broom-missing-mono-font-probe";
const APPLE_MONO_FONTS: &[&str] = &[".SF NS Mono", "SF Mono"];

/// Cached OpenType `tnum` (tabular figures) on macOS's native SF Pro system font.
/// Keeps hero metrics and mixed CJK/numeric labels crisp and Apple-native while aligning digits.
pub fn tabular_features() -> FontFeatures {
    static FEATURES: LazyLock<FontFeatures> =
        LazyLock::new(|| FontFeatures(Arc::new(vec![("tnum".to_string(), 1)])));
    FEATURES.clone()
}

/// Cached OpenType `tnum` + `zero` for pure-ASCII technical readouts (axes, dates, version tags).
pub fn mono_features() -> FontFeatures {
    static FEATURES: LazyLock<FontFeatures> = LazyLock::new(|| {
        FontFeatures(Arc::new(vec![
            ("tnum".to_string(), 1),
            ("zero".to_string(), 1),
        ]))
    });
    FEATURES.clone()
}

/// Resolves macOS's native Apple monospace font (`.SF NS Mono` -> theme fallback `Menlo`).
/// Deliberately avoids third-party quirky coding fonts like `Maple Mono`.
pub fn mono_font_family(cx: &App) -> SharedString {
    static RESOLVED: OnceLock<SharedString> = OnceLock::new();
    RESOLVED
        .get_or_init(|| {
            let text_system = cx.text_system();
            let missing = text_system.resolve_font(&font(MISSING_FONT_PROBE));
            for candidate in APPLE_MONO_FONTS {
                if text_system.resolve_font(&font(*candidate)) != missing {
                    return SharedString::from(*candidate);
                }
            }
            cx.theme().mono_font_family.clone()
        })
        .clone()
}

/// Native macOS SF Pro container with `tabular-nums` for hero numbers, byte sizes, counts,
/// and mixed CJK/numeric UI strings.
pub fn tabular_div() -> Div {
    div().font_features(tabular_features())
}

/// Pure-ASCII Apple SF Mono container (`tnum` + `zero`) for chart axis ticks, dates, and version pills.
pub fn mono_div(cx: &App) -> Div {
    div()
        .font_family(mono_font_family(cx))
        .font_features(mono_features())
}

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

/// Whether the window should render solid opaque surfaces instead of frosted translucency.
fn is_solid_surface() -> bool {
    crate::platform::reduce_transparency()
        || crate::preferences::WindowOpacity::current_pct()
            >= crate::preferences::WindowOpacity::MAX_PCT
}

/// L1 Liquid Glass sidebar fill over GPUI `WindowBackgroundAppearance::Blurred`.
/// Scales dynamically with user-configured `WindowOpacity` while staying slightly airier than canvas.
pub fn glass_sidebar_bg(cx: &App) -> Background {
    let dark = cx.theme().mode.is_dark();
    if is_solid_surface() {
        return if dark {
            rgb(0x181a22).into()
        } else {
            rgb(0xf2f4f9).into()
        };
    }
    let p = crate::preferences::WindowOpacity::optical();
    if dark {
        let top = (p * 0.86).clamp(0.02, 0.90);
        let bot = (p * 0.92).clamp(0.04, 0.94);
        linear_gradient(
            180.0,
            linear_color_stop(rgb(0x1b1e28).opacity(top), 0.0),
            linear_color_stop(rgb(0x151821).opacity(bot), 1.0),
        )
    } else {
        let top = (p * 0.90).clamp(0.03, 0.94);
        let bot = (p * 0.82).clamp(0.02, 0.88);
        linear_gradient(
            180.0,
            linear_color_stop(rgb(0xf4f6fb).opacity(top), 0.0),
            linear_color_stop(rgb(0xeaeef7).opacity(bot), 1.0),
        )
    }
}

/// L1 Liquid Glass main canvas wash over GPUI `WindowBackgroundAppearance::Blurred`.
/// Driven live by `WindowOpacity::optical()` across `5%..=100%`.
pub fn glass_canvas_bg(cx: &App) -> Background {
    let dark = cx.theme().mode.is_dark();
    if is_solid_surface() {
        return if dark {
            rgb(0x13151b).into()
        } else {
            rgb(0xfafbfd).into()
        };
    }
    let p = crate::preferences::WindowOpacity::optical();
    if dark {
        let top = (p * 0.96).clamp(0.03, 0.95);
        let bot = p.clamp(0.05, 0.98);
        linear_gradient(
            180.0,
            linear_color_stop(rgb(0x161922).opacity(top), 0.0),
            linear_color_stop(rgb(0x13161e).opacity(bot), 1.0),
        )
    } else {
        let top = (p * 0.98).clamp(0.04, 0.97);
        let bot = (p * 0.92).clamp(0.03, 0.92);
        linear_gradient(
            180.0,
            linear_color_stop(rgb(0xfafbfd).opacity(top), 0.0),
            linear_color_stop(rgb(0xf4f6fb).opacity(bot), 1.0),
        )
    }
}

/// Subtle frosted top titlebar strip rendered inside the main canvas.
pub fn glass_toolbar_bg(cx: &App) -> Hsla {
    let dark = cx.theme().mode.is_dark();
    if is_solid_surface() {
        return if dark {
            rgb(0x181b23).into()
        } else {
            rgb(0xf4f6fa).into()
        };
    }
    let p = crate::preferences::WindowOpacity::optical();
    if dark {
        rgb(0x1f2432).opacity((p * 0.34).clamp(0.02, 0.36)).into()
    } else {
        rgb(0xffffff).opacity((p * 0.56).clamp(0.04, 0.58)).into()
    }
}

/// High-contrast pinned bottom action bar surface (prevents scrolled rows from ghosting through
/// in GPUI where per-element backdrop-filter blur is unavailable).
pub fn glass_bottom_bar_bg(cx: &App) -> Hsla {
    let dark = cx.theme().mode.is_dark();
    if is_solid_surface() {
        return if dark {
            rgb(0x161922).into()
        } else {
            rgb(0xf6f8fc).into()
        };
    }
    let alpha = (0.54 + crate::preferences::WindowOpacity::optical() * 0.40).clamp(0.55, 0.94);
    if dark {
        rgb(0x181b25).opacity(alpha).into()
    } else {
        rgb(0xf9fafd).opacity(alpha).into()
    }
}

/// Luminous frosted toolbar fill for in-page batch selection / filter strips.
pub fn glass_batch_bar_bg(cx: &App) -> Hsla {
    let dark = cx.theme().mode.is_dark();
    if is_solid_surface() {
        return if dark {
            rgb(0x1b1e28).into()
        } else {
            rgb(0xf2f4f9).into()
        };
    }
    let p = crate::preferences::WindowOpacity::optical();
    if dark {
        white().opacity((0.045 + p * 0.03).clamp(0.045, 0.08))
    } else {
        let alpha = (0.12 + p * 0.76).clamp(0.12, 0.88);
        rgb(0xffffff).opacity(alpha).into()
    }
}

/// Specular hairline glass edge / divider that catches light crisply in both themes.
pub fn glass_border_color(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        white().opacity(0.12)
    } else {
        black().opacity(0.08)
    }
}

/// Ultra-fine inner row separator inside cards and recessed wells.
pub fn glass_hairline_color(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        white().opacity(0.08)
    } else {
        black().opacity(0.06)
    }
}

/// Subtle additive white-frost hover fill (avoids muddy opaque gray blocks over glass).
pub fn glass_row_hover_bg(cx: &App) -> Hsla {
    if cx.theme().mode.is_dark() {
        white().opacity(0.065)
    } else {
        black().opacity(0.035)
    }
}

/// L5 high-contrast frosted modal sheet surface (Clean Sheet, Alert, Force Quit, Treemap preview).
pub fn glass_modal_surface(cx: &App) -> Div {
    let dark = cx.theme().mode.is_dark();
    let solid = is_solid_surface();
    let alpha = (0.68 + crate::preferences::WindowOpacity::optical() * 0.28).clamp(0.68, 0.96);
    div()
        .bg(if dark {
            if solid {
                rgb(0x181b24).into()
            } else {
                Hsla::from(rgb(0x1a1e29).opacity(alpha))
            }
        } else if solid {
            rgb(0xffffff).into()
        } else {
            Hsla::from(rgb(0xffffff).opacity(alpha))
        })
        .border_1()
        .border_color(if dark {
            white().opacity(0.15)
        } else {
            black().opacity(0.09)
        })
        .shadow_xl()
}

/// L2 Outer Frosted Glass module card surface lifted gently above the canvas.
pub fn card_surface(cx: &App) -> Div {
    let dark = cx.theme().mode.is_dark();
    let solid = is_solid_surface();
    let light_alpha =
        (0.08 + crate::preferences::WindowOpacity::optical() * 0.84).clamp(0.08, 0.92);
    div()
        .bg(if dark {
            if solid {
                rgb(0x1c1f29).into()
            } else {
                white().opacity(0.06)
            }
        } else if solid {
            rgb(0xffffff).into()
        } else {
            Hsla::from(rgb(0xffffff).opacity(light_alpha))
        })
        .border_1()
        .border_color(if dark {
            white().opacity(0.12)
        } else {
            black().opacity(0.07)
        })
        .shadow_xs()
}

/// Unified macOS precision desktop corner-radius scale (concentric & taut).
pub const RADIUS_MODAL: f32 = 12.0;
pub const RADIUS_CARD: f32 = 10.0;
pub const RADIUS_WELL: f32 = 8.0;
pub const RADIUS_TILE: f32 = 7.0;
pub const RADIUS_CHIP: f32 = 6.0;

/// L3 Inner Recessed Glass Well (Glass-in-Glass): carved-in basin nested inside `card_surface`.
pub fn recessed_well(cx: &App) -> Div {
    let dark = cx.theme().mode.is_dark();
    let solid = is_solid_surface();
    let dark_alpha = (0.03 + crate::preferences::WindowOpacity::optical() * 0.44).clamp(0.04, 0.48);
    div()
        .rounded(px(RADIUS_WELL))
        .bg(if dark {
            if solid {
                rgb(0x101218).into()
            } else {
                Hsla::from(rgb(0x0c0e15).opacity(dark_alpha))
            }
        } else if solid {
            rgb(0xf1f4f9).into()
        } else {
            Hsla::from(rgb(0x0f172a).opacity(0.04))
        })
        .border_1()
        .border_color(if dark {
            white().opacity(0.08)
        } else {
            black().opacity(0.06)
        })
}

/// L4 Additive White Frost micro-tile nested inside a recessed well or outer card.
pub fn micro_tile(cx: &App) -> Div {
    let dark = cx.theme().mode.is_dark();
    let light_alpha =
        (0.12 + crate::preferences::WindowOpacity::optical() * 0.80).clamp(0.12, 0.92);
    div()
        .rounded(px(RADIUS_TILE))
        .bg(if dark {
            white().opacity(0.065)
        } else {
            rgb(0xffffff).opacity(light_alpha).into()
        })
        .border_1()
        .border_color(if dark {
            white().opacity(0.11)
        } else {
            black().opacity(0.065)
        })
}

/// Compact summary pill placed on the right edge of module headers (e.g. `12 items · 38 GB`).
pub fn meta_pill(text: String, cx: &App) -> impl IntoElement {
    let dark = cx.theme().mode.is_dark();
    tabular_div()
        .px(px(8.))
        .py(px(2.5))
        .rounded(px(RADIUS_CHIP))
        .bg(if dark {
            white().opacity(0.08)
        } else {
            black().opacity(0.045)
        })
        .border_1()
        .border_color(if dark {
            white().opacity(0.12)
        } else {
            black().opacity(0.07)
        })
        .text_size(px(11.5))
        .line_height(px(15.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().foreground.opacity(0.82))
        .flex_shrink_0()
        .child(text)
}

/// Compact frosted squircle icon container for workbench module headers and kind cards.
pub fn module_icon_well(icon: IconName, tint: Rgba, cx: &App) -> impl IntoElement {
    let dark = cx.theme().mode.is_dark();
    div()
        .size(px(26.))
        .rounded(px(RADIUS_CHIP))
        .bg(tint.opacity(if dark { 0.16 } else { 0.12 }))
        .border_1()
        .border_color(tint.opacity(if dark { 0.28 } else { 0.20 }))
        .flex()
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .child(icon_px(icon, px(14.), tint.into()))
}

/// Standardized Smoked Glass module header strip: leading icon well + title/subtitle + trailing metadata.
pub fn module_header(
    icon: IconName,
    tint: Rgba,
    title: String,
    subtitle: Option<String>,
    trailing: Option<AnyElement>,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .min_w_0()
                .child(module_icon_well(icon, tint, cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .min_w_0()
                        .child(
                            div()
                                .text_size(px(14.))
                                .line_height(px(18.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .truncate()
                                .child(title),
                        )
                        .when_some(subtitle, |d, sub| {
                            d.child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(15.))
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(sub),
                            )
                        }),
                ),
        )
        .when_some(trailing, |d, t| d.child(div().flex_shrink_0().child(t)))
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

/// Native macOS Liquid Glass segmented control track: recessed translucent rail.
pub fn segmented_track(items: Vec<AnyElement>, cx: &App) -> AnyElement {
    let dark = cx.theme().mode.is_dark();
    div()
        .flex()
        .items_center()
        .p(px(2.5))
        .rounded(px(RADIUS_TILE))
        .bg(if dark {
            white().opacity(0.07)
        } else {
            black().opacity(0.055)
        })
        .border_1()
        .border_color(if dark {
            white().opacity(0.08)
        } else {
            black().opacity(0.045)
        })
        .gap(px(2.))
        .children(items)
        .into_any_element()
}

/// Native macOS Liquid Glass segmented control item: floating frosted/white thumb when picked.
pub fn segmented_item(
    id: impl Into<SharedString>,
    label: String,
    picked: bool,
    cx: &App,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let dark = cx.theme().mode.is_dark();
    div()
        .id(ElementId::Name(id.into()))
        .text_size(px(12.))
        .line_height(px(16.))
        .font_weight(if picked {
            FontWeight::SEMIBOLD
        } else {
            FontWeight::MEDIUM
        })
        .px(px(11.))
        .py(px(4.5))
        .rounded(px(5.5))
        .cursor_pointer()
        .when(picked, |d| {
            d.bg(if dark {
                white().opacity(0.16)
            } else {
                rgb(0xffffff).into()
            })
            .text_color(cx.theme().foreground)
            .border_1()
            .border_color(if dark {
                white().opacity(0.20)
            } else {
                black().opacity(0.06)
            })
            .shadow_xs()
        })
        .when(!picked, |d| {
            d.border_1()
                .border_color(transparent_black())
                .text_color(cx.theme().muted_foreground)
                .hover(|d| d.text_color(cx.theme().foreground))
        })
        .child(label)
        .on_click(on_click)
        .into_any_element()
}

/// Sleek macOS-style stacked segmented horizontal capacity bar.
pub fn capacity_bar(segs: &[Segment], total: u64, height: Pixels, cx: &App) -> impl IntoElement {
    let total_f = total.max(1) as f64;
    let visible: Vec<&Segment> = segs.iter().filter(|s| s.bytes > 0).collect();
    let dark = cx.theme().mode.is_dark();
    let track_bg = if dark {
        rgb(0xffffff).opacity(0.08)
    } else {
        rgb(0x000000).opacity(0.06)
    };
    let track_border = if dark {
        white().opacity(0.09)
    } else {
        black().opacity(0.06)
    };
    div()
        .h(height)
        .w_full()
        .rounded(height * 0.42)
        .bg(track_bg)
        .border_1()
        .border_color(track_border)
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
            tabular_div()
                .text_xs()
                .font_weight(FontWeight::MEDIUM)
                .text_color(cx.theme().foreground)
                .child(fmt_bytes(bytes)),
        )
        .into_any_element()
}

/// Iconic split metric display: large bold native SF Pro (`tabular-nums`) numeral with muted baseline unit.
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
            tabular_div()
                .text_size(size)
                .line_height(size * 1.06)
                .font_weight(FontWeight::BOLD)
                .text_color(cx.theme().foreground)
                .child(num),
        )
        .when(!unit.is_empty(), |d| {
            d.child(
                tabular_div()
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
                rgb(0x12151e).opacity(0.88)
            } else {
                rgb(0xffffff).opacity(0.88)
            })
            .border_1()
            .border_color(if dark {
                white().opacity(0.13)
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
                tabular_div()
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
                .rounded(px(14.))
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
            let row_hover = glass_row_hover_bg(cx);
            div()
                .id(ElementId::Name(format!("sel-row-{}", item.id).into()))
                .flex()
                .items_center()
                .gap(px(10.))
                .px_2()
                .py(px(6.))
                .rounded_lg()
                .hover(move |d| d.bg(row_hover))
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
                    tabular_div()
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
