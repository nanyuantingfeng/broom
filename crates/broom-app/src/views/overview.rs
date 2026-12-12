//! The overview: free space, the 10-band capacity bar, the hero reclaim card with expandable
//! picked-items drawer, the 3-column kind grid, and honest numbers.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{bytes as fmt_bytes, count as fmt_count, l};
use disk_core::model::ThingKind;

use crate::app_model::{AppModel, Page, Section, kind_color};
use crate::views::components::{
    big_number_bytes, capacity_bar, card_surface, icon_px, kind_icon, legend, live_badge, segments,
    selected_items_list,
};

pub struct OverviewView {
    pub model: Entity<AppModel>,
    show_picked: bool,
}

impl OverviewView {
    pub fn new(model: Entity<AppModel>, cx: &mut Context<Self>) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        OverviewView {
            model,
            show_picked: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn kind_card(
        &self,
        k: ThingKind,
        n: usize,
        with_detail: usize,
        total_items: usize,
        reclaim: u64,
        selected: u64,
        occupied: u64,
        browser_records: usize,
        browser_cache: u64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let color = kind_color(k);
        let headline = match k {
            ThingKind::AppData | ThingKind::App => fmt_bytes(occupied),
            ThingKind::Browser => {
                if browser_records == 1 {
                    "1 record".to_string()
                } else {
                    l(
                        &format!("{} 条", fmt_count(browser_records as i64)),
                        &format!("{} records", fmt_count(browser_records as i64)),
                    )
                }
            }
            _ => fmt_bytes(reclaim),
        };
        let subtitle = match k {
            ThingKind::Project => l(
                &format!("{n} 个项目有可再生的产物，{with_detail} 个在沉睡"),
                &format!("{n} projects with rebuildable output, {with_detail} asleep"),
            ),
            ThingKind::AppData => l(
                "微信、Chrome 这类只能在应用里清理，这里告诉你怎么做",
                "WeChat, Chrome…: cleaned inside each app; here's how",
            ),
            ThingKind::App => l(
                &format!("{n} 个应用连同数据，{with_detail} 个三个月没打开"),
                &format!("{n} apps with their data, {with_detail} unused for 3 months"),
            ),
            ThingKind::LargeFile => {
                if selected > 0 {
                    l(
                        &format!("已勾选 {}", fmt_bytes(selected)),
                        &format!("{} selected", fmt_bytes(selected)),
                    )
                } else {
                    l(
                        &format!("{total_items} 个别处没列出的大文件，都没勾"),
                        &format!("{total_items} big files nothing else lists, none ticked"),
                    )
                }
            }
            ThingKind::Browser => l(
                &format!(
                    "{n} 个浏览器的浏览记录和 Cookie；缓存 {}",
                    fmt_bytes(browser_cache)
                ),
                &format!(
                    "history and cookies in {n} browsers; {} of cache",
                    fmt_bytes(browser_cache)
                ),
            ),
            _ => {
                if selected > 0 {
                    l(
                        &format!("已勾选 {}", fmt_bytes(selected)),
                        &format!("{} selected", fmt_bytes(selected)),
                    )
                } else {
                    l(
                        &format!("{n} 组，默认都没勾，需要你决定"),
                        &format!("{n} groups, none preselected"),
                    )
                }
            }
        };
        let section = Section::RECLAIM
            .into_iter()
            .chain([Section::Browsers])
            .find(|s| s.kind() == Some(k))
            .unwrap_or(Section::Overview);

        let dark = cx.theme().mode.is_dark();
        let hover_bg = if dark {
            cx.theme().accent
        } else {
            cx.theme().muted
        };

        card_surface(cx)
            .id(ElementId::Name(format!("kind-{k:?}").into()))
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(18.))
            .rounded(px(16.))
            .cursor_pointer()
            .hover(move |d| d.bg(hover_bg))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.model
                    .update(cx, |m, cx| m.set_page(Page::Section(section), cx));
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon_px(kind_icon(k), px(16.), color.into()))
                    .child(
                        div()
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(k.title()),
                    )
                    .child(div().ml_auto().child(icon_px(
                        IconName::ChevronRight,
                        px(14.),
                        cx.theme().muted_foreground.opacity(0.65),
                    ))),
            )
            .child(
                div()
                    .text_size(px(26.))
                    .line_height(px(30.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(cx.theme().foreground)
                    .child(headline),
            )
            .child(
                div()
                    .text_xs()
                    .line_height(px(17.))
                    .text_color(cx.theme().muted_foreground)
                    .child(subtitle),
            )
            .into_any_element()
    }
}

impl Render for OverviewView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let show_picked = self.show_picked;
        let (
            segs,
            plan,
            all_things,
            free,
            total,
            used,
            undecided,
            has_access,
            is_busy,
            sys_things,
            badge,
        ) = {
            let m = self.model.read(cx);
            (
                segments(m, cx),
                m.plan(),
                if show_picked { m.things() } else { Vec::new() },
                m.volume.free,
                m.volume.total,
                m.volume.used(),
                m.undecided(),
                m.has_full_disk_access,
                m.is_busy(),
                m.things_of(ThingKind::System),
                live_badge(m, cx).into_any_element(),
            )
        };

        let mut cards: Vec<AnyElement> = Vec::new();
        {
            let m = self.model.read(cx);
            let browser_records = m.browser_records();
            let browser_cache = m.reclaimable(ThingKind::Browser);
            let slice = m.things_slice();
            let per: Vec<(ThingKind, usize, usize, usize, u64, u64, u64)> = [
                ThingKind::Project,
                ThingKind::Media,
                ThingKind::DevCache,
                ThingKind::Model,
                ThingKind::LargeFile,
                ThingKind::App,
                ThingKind::AppData,
                ThingKind::Browser,
            ]
            .into_iter()
            .map(|k| {
                let mut count = 0usize;
                let mut with_detail = 0usize;
                let mut total_items = 0usize;
                for t in slice.iter().filter(|t| t.kind == k) {
                    count += 1;
                    if t.detail.is_some() {
                        with_detail += 1;
                    }
                    total_items += t.items.len();
                }
                (
                    k,
                    count,
                    with_detail,
                    total_items,
                    m.reclaimable(k),
                    m.selected_bytes(k),
                    m.occupied(k),
                )
            })
            .collect();
            let _ = m;
            for (k, n, with_detail, total_items, reclaim, selected, occupied) in per {
                cards.push(self.kind_card(
                    k,
                    n,
                    with_detail,
                    total_items,
                    reclaim,
                    selected,
                    occupied,
                    browser_records,
                    browser_cache,
                    cx,
                ));
            }
        }

        let n_items = plan.items.len();

        div()
            .size_full()
            .overflow_y_scrollbar()
            .id("overview-scroll")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(26.))
                    .max_w(px(1080.))
                    .px(px(32.))
                    .py(px(28.))
                    // Top free space hero & right-aligned disk summary.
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
                                            .child(l("可用空间", "Free space")),
                                    )
                                    .child(big_number_bytes(free, px(54.), cx)),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .gap(px(4.))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(l(
                                                &format!("磁盘 {}", fmt_bytes(total)),
                                                &format!("Disk {}", fmt_bytes(total)),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(l(
                                                &format!("已用 {}", fmt_bytes(used)),
                                                &format!("Used {}", fmt_bytes(used)),
                                            )),
                                    )
                                    .child(badge),
                            ),
                    )
                    // Full Disk Access banner when needed.
                    .when(
                        !has_access
                            && !disk_core::privacy::ALWAYS_SKIP
                                .load(std::sync::atomic::Ordering::Relaxed),
                        |d| {
                            d.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(14.))
                                    .p(px(16.))
                                    .rounded(px(14.))
                                    .bg(rgb(0xff9f0a).opacity(0.09))
                                    .border_1()
                                    .border_color(rgb(0xff9f0a).opacity(0.24))
                                    .child(
                                        div()
                                            .size(px(36.))
                                            .rounded(px(10.))
                                            .bg(rgb(0xff9f0a).opacity(0.14))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .flex_shrink_0()
                                            .child(icon_px(
                                                IconName::Lock,
                                                px(18.),
                                                rgb(0xff9f0a).into(),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap(px(3.))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(cx.theme().foreground)
                                                    .child(l(
                                                        "下载、文稿、桌面和其他 App 的数据暂时没算进来",
                                                        "Downloads, Documents, Desktop and other apps' data are not counted yet",
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(l(
                                                        "macOS 读这些文件夹前要逐个询问。开启「完全磁盘访问」后一次到位，之后它们也会实时更新。",
                                                        "macOS asks before each of these can be read. Turn on Full Disk Access once and they are counted and followed live too.",
                                                    )),
                                            ),
                                    )
                                    .child(
                                        Button::new("tcc")
                                            .outline()
                                            .small()
                                            .label(l("打开系统设置", "Open System Settings"))
                                            .on_click(|_, _, _| {
                                                crate::platform::open_url(
                                                    "x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles",
                                                );
                                            }),
                                    ),
                            )
                        },
                    )
                    // Stacked capacity bar + flow legend.
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(12.))
                            .child(capacity_bar(&segs, total, px(16.), cx))
                            .child(legend(&segs, free, cx)),
                    )
                    // Reclaim hero card.
                    .child(
                        card_surface(cx)
                            .flex()
                            .flex_col()
                            .gap(px(16.))
                            .p(px(24.))
                            .rounded(px(20.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_6()
                                    .child(
                                        div()
                                            .flex_1()
                                            .flex()
                                            .flex_col()
                                            .gap(px(6.))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(l("还能放心腾出", "You can safely free")),
                                            )
                                            .child(big_number_bytes(plan.freed, px(40.), cx))
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(l(
                                                        &format!("已经替你勾好 {n_items} 项：都是能重新生成的东西，或者工具自己会清理的缓存。"),
                                                        &format!("{n_items} items are preselected: all rebuildable, or caches the tools clean themselves."),
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .flex()
                                                    .flex_wrap()
                                                    .items_center()
                                                    .gap_x(px(16.))
                                                    .gap_y(px(6.))
                                                    .pt(px(4.))
                                                    .when(n_items > 0, |d| {
                                                        d.child(
                                                            div()
                                                                .id("toggle-picked")
                                                                .flex()
                                                                .items_center()
                                                                .gap(px(4.))
                                                                .text_xs()
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(cx.theme().primary)
                                                                .cursor_pointer()
                                                                .hover(|d| d.opacity(0.8))
                                                                .on_click(cx.listener(|this, _, _, cx| {
                                                                    this.show_picked = !this.show_picked;
                                                                    cx.notify();
                                                                }))
                                                                .child(if show_picked {
                                                                    l("收起已选项", "Hide selected items")
                                                                } else {
                                                                    l(
                                                                        &format!("查看这 {n_items} 项"),
                                                                        &format!("See the {n_items} items"),
                                                                    )
                                                                })
                                                                .child(icon_px(
                                                                    if show_picked {
                                                                        IconName::ChevronUp
                                                                    } else {
                                                                        IconName::ChevronDown
                                                                    },
                                                                    px(13.),
                                                                    cx.theme().primary,
                                                                )),
                                                        )
                                                    })
                                                    .when(undecided > 1_000_000_000, |d| {
                                                        d.child(
                                                            div()
                                                                .id("undecided-link")
                                                                .flex()
                                                                .items_center()
                                                                .gap(px(5.))
                                                                .text_xs()
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(cx.theme().primary)
                                                                .cursor_pointer()
                                                                .hover(|d| d.opacity(0.8))
                                                                .on_click(cx.listener(|this, _, _, cx| {
                                                                    this.model.update(cx, |m, cx| {
                                                                        m.set_page(
                                                                            Page::Section(Section::DevCache),
                                                                            cx,
                                                                        );
                                                                    });
                                                                }))
                                                                .child(icon_px(
                                                                    IconName::Hand,
                                                                    px(13.),
                                                                    cx.theme().primary,
                                                                ))
                                                                .child(l(
                                                                    &format!("另有 {} 等你决定：模拟器、uv 缓存、大文件、还在用的项目…", fmt_bytes(undecided)),
                                                                    &format!("{} more awaits your call: simulators, uv cache, large files, active projects…", fmt_bytes(undecided)),
                                                                )),
                                                        )
                                                    }),
                                            ),
                                    )
                                    .child(
                                        Button::new("clean")
                                            .primary()
                                            .large()
                                            .rounded(px(999.))
                                            .icon(IconName::Sparkles)
                                            .label(l("一键清理", "Clean Up"))
                                            .disabled(n_items == 0 || is_busy)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.model.update(cx, |m, cx| {
                                                    m.confirm_clean_up(None, None, cx);
                                                });
                                            })),
                                    ),
                            )
                            .when(show_picked && n_items > 0, |d| {
                                d.child(
                                    div()
                                        .border_t_1()
                                        .border_color(cx.theme().border)
                                        .pt_3()
                                        .child(selected_items_list(
                                            self.model.clone(),
                                            &plan.items,
                                            &all_things,
                                            px(300.),
                                            cx,
                                        )),
                                )
                            }),
                    )
                    // 3-column symmetric kind cards grid.
                    .child(div().grid().grid_cols(3).gap(px(14.)).children(cards))
                    // Honest numbers section.
                    .when(!sys_things.is_empty(), |d| {
                        d.child(
                            div()
                                .flex()
                                .flex_col()
                                .gap(px(10.))
                                .pt_2()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(cx.theme().foreground)
                                        .child(l("账算清楚", "Honest numbers")),
                                )
                                .child(
                                    card_surface(cx)
                                        .rounded(px(14.))
                                        .p(px(14.))
                                        .flex()
                                        .flex_col()
                                        .gap(px(10.))
                                        .children(sys_things.iter().map(|t| {
                                            div()
                                                .flex()
                                                .items_start()
                                                .gap(px(10.))
                                                .child(div().pt(px(2.)).child(icon_px(
                                                    IconName::Info,
                                                    px(14.),
                                                    cx.theme().muted_foreground,
                                                )))
                                                .child(
                                                    div()
                                                        .flex_1()
                                                        .flex()
                                                        .flex_col()
                                                        .gap(px(2.))
                                                        .child(
                                                            div()
                                                                .flex()
                                                                .items_baseline()
                                                                .gap_2()
                                                                .child(
                                                                    div()
                                                                        .text_sm()
                                                                        .font_weight(FontWeight::MEDIUM)
                                                                        .text_color(cx.theme().foreground)
                                                                        .child(t.title.clone()),
                                                                )
                                                                .when(t.bytes > 0, |d| {
                                                                    d.child(
                                                                        div()
                                                                            .text_xs()
                                                                            .text_color(cx.theme().muted_foreground)
                                                                            .child(fmt_bytes(t.bytes)),
                                                                    )
                                                                }),
                                                        )
                                                        .when_some(t.detail.clone(), |d, d2| {
                                                            d.child(
                                                                div()
                                                                    .text_xs()
                                                                    .text_color(cx.theme().muted_foreground)
                                                                    .child(d2),
                                                            )
                                                        }),
                                                )
                                                .into_any_element()
                                        })),
                                ),
                        )
                    }),
            )
    }
}
