//! One category's list of things: big metric header, live search bar, collapsible groups with
//! tri-state selection, item details with AppData paths & warnings, and a wired bottom SelectionBar.

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{ago, bytes as fmt_bytes, l, now, tilde};
use disk_core::model::{ReclaimItem, Thing, ThingKind, Tier};
use disk_core::reclaim::Executor;

use crate::app_model::{AppModel, Phase, kind_color};
use crate::views::components::{
    RADIUS_CARD, RADIUS_CHIP, RADIUS_WELL, amount, big_number_bytes, card_surface,
    glass_batch_bar_bg, glass_border_color, glass_bottom_bar_bg, glass_hairline_color,
    glass_row_hover_bg, icon_px, kind_icon, meta_pill, module_icon_well, recessed_well,
    selected_items_list, tabular_div, tier_badge,
};
use crate::views::thumbnail::{app_icon_tile, file_thumbnail, large_file_icon};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortBy {
    Size,
    Oldest,
    Name,
}

pub struct CategoryView {
    pub model: Entity<AppModel>,
    pub kind: ThingKind,
    expanded: HashSet<String>,
    expanded_app_data: HashSet<String>,
    show_selected_drawer: bool,
    sort_by: SortBy,
    query: String,
    input: Entity<InputState>,
    last_zh: bool,
}

impl CategoryView {
    pub fn new(
        model: Entity<AppModel>,
        kind: ThingKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder(l("搜索", "Search")));
        cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.query = input.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        CategoryView {
            model,
            kind,
            expanded: HashSet::new(),
            expanded_app_data: HashSet::new(),
            show_selected_drawer: false,
            sort_by: SortBy::Size,
            query: String::new(),
            input,
            last_zh: disk_core::fmt::is_chinese(),
        }
    }

    fn toggle_expand(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.expanded.contains(id) {
            self.expanded.remove(id);
        } else {
            self.expanded.insert(id.to_string());
        }
        cx.notify();
    }

    fn batch_chip(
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

    /// Compact macOS batch toolbar for selection (Select All / Safe Only / Invert / Clear),
    /// sorting, and Expand/Collapse All across the currently visible groups.
    fn batch_bar(
        &self,
        things: &[Thing],
        selection: &HashSet<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = cx.theme().mode.is_dark();
        let color = kind_color(self.kind);

        let all_selectable: Vec<&ReclaimItem> = things
            .iter()
            .flat_map(|t| t.items.iter())
            .filter(|i| i.tier < Tier::Guide)
            .collect();
        let all_ids: Vec<String> = all_selectable.iter().map(|i| i.id.clone()).collect();
        let selected_count = all_selectable
            .iter()
            .filter(|i| selection.contains(&i.id))
            .count();

        let safe_mode = matches!(self.kind, ThingKind::App | ThingKind::Browser);
        let cache_ids: Vec<String> = all_selectable
            .iter()
            .filter(|i| i.tier == Tier::Regenerable)
            .map(|i| i.id.clone())
            .collect();
        let cache_selected_count = cache_ids
            .iter()
            .filter(|id| selection.contains(id.as_str()))
            .count();

        let preselected_ids: Vec<String> = all_selectable
            .iter()
            .filter(|i| i.preselected)
            .map(|i| i.id.clone())
            .collect();
        let non_preselected_ids: Vec<String> = all_selectable
            .iter()
            .filter(|i| !i.preselected)
            .map(|i| i.id.clone())
            .collect();

        let visible_thing_ids: Vec<String> = things.iter().map(|t| t.id.clone()).collect();
        let all_expanded = !visible_thing_ids.is_empty()
            && visible_thing_ids
                .iter()
                .all(|id| self.expanded.contains(id));

        let has_dates = things.iter().any(|t| t.last_active.is_some());

        let mut left_controls: Vec<AnyElement> = Vec::new();
        if self.kind != ThingKind::AppData && !all_selectable.is_empty() {
            if safe_mode {
                // For Apps & Browsers, batch selection targets rebuildable caches only (never bulk Uninstall / Erase).
                if !cache_ids.is_empty() {
                    let all_caches = cache_selected_count == cache_ids.len();
                    let some_caches = cache_selected_count > 0 && !all_caches;
                    let ids_click = cache_ids.clone();
                    left_controls.push(
                        div()
                            .id("batch-select-caches")
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .px(px(8.))
                            .py(px(4.))
                            .rounded(px(7.))
                            .cursor_pointer()
                            .hover(|d| {
                                d.bg(if dark {
                                    white().opacity(0.07)
                                } else {
                                    black().opacity(0.05)
                                })
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.model.update(cx, |m, cx| {
                                    m.set_selected(&ids_click, !all_caches, cx);
                                });
                            }))
                            .child(
                                div()
                                    .size(px(16.))
                                    .rounded(px(4.5))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(all_caches || some_caches, |d| d.bg(color))
                                    .when(!all_caches && !some_caches, |d| {
                                        d.border_1()
                                            .border_color(cx.theme().muted_foreground.opacity(0.5))
                                    })
                                    .when(all_caches, |d| {
                                        d.child(icon_px(IconName::Check, px(10.), white()))
                                    })
                                    .when(some_caches, |d| {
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
                                    .child(if all_caches {
                                        l("取消全选缓存", "Deselect Caches")
                                    } else {
                                        l(
                                            &format!("全选缓存 ({})", cache_ids.len()),
                                            &format!("All Caches ({})", cache_ids.len()),
                                        )
                                    }),
                            )
                            .into_any_element(),
                    );
                }
            } else {
                let all_selected = selected_count == all_ids.len();
                let some_selected = selected_count > 0 && !all_selected;
                let ids_toggle = all_ids.clone();
                left_controls.push(
                    div()
                        .id("batch-select-all")
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .px(px(8.))
                        .py(px(4.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(|d| {
                            d.bg(if dark {
                                white().opacity(0.07)
                            } else {
                                black().opacity(0.05)
                            })
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.model.update(cx, |m, cx| {
                                m.set_selected(&ids_toggle, !all_selected, cx);
                            });
                        }))
                        .child(
                            div()
                                .size(px(16.))
                                .rounded(px(4.5))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(all_selected || some_selected, |d| d.bg(color))
                                .when(!all_selected && !some_selected, |d| {
                                    d.border_1()
                                        .border_color(cx.theme().muted_foreground.opacity(0.5))
                                })
                                .when(all_selected, |d| {
                                    d.child(icon_px(IconName::Check, px(10.), white()))
                                })
                                .when(some_selected, |d| {
                                    d.child(div().w(px(7.)).h(px(2.)).rounded_full().bg(white()))
                                }),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(cx.theme().foreground)
                                .child(if all_selected {
                                    l("取消全选", "Deselect All")
                                } else if some_selected {
                                    l(
                                        &format!("全选 ({selected_count}/{})", all_ids.len()),
                                        &format!("Select All ({selected_count}/{})", all_ids.len()),
                                    )
                                } else {
                                    l(
                                        &format!("全选 ({})", all_ids.len()),
                                        &format!("Select All ({})", all_ids.len()),
                                    )
                                }),
                        )
                        .into_any_element(),
                );

                // Safe Only (preselected items in current view)
                if !preselected_ids.is_empty() {
                    let is_exact_safe = preselected_ids.iter().all(|id| selection.contains(id))
                        && non_preselected_ids.iter().all(|id| !selection.contains(id));
                    let sel_safe = preselected_ids.clone();
                    let desel_safe = non_preselected_ids.clone();
                    left_controls.push(Self::batch_chip(
                        "batch-safe-only",
                        l("仅选推荐", "Safe Only"),
                        is_exact_safe,
                        cx,
                        cx.listener(move |this, _, _, cx| {
                            this.model.update(cx, |m, cx| {
                                m.apply_selection_batch(&sel_safe, &desel_safe, cx);
                            });
                        }),
                    ));
                }

                // Invert selection on visible items
                let to_select: Vec<String> = all_ids
                    .iter()
                    .filter(|id| !selection.contains(id.as_str()))
                    .cloned()
                    .collect();
                let to_deselect: Vec<String> = all_ids
                    .iter()
                    .filter(|id| selection.contains(id.as_str()))
                    .cloned()
                    .collect();
                left_controls.push(Self::batch_chip(
                    "batch-invert",
                    l("反选", "Invert"),
                    false,
                    cx,
                    cx.listener(move |this, _, _, cx| {
                        this.model.update(cx, |m, cx| {
                            m.apply_selection_batch(&to_select, &to_deselect, cx);
                        });
                    }),
                ));
            }

            if selected_count > 0 {
                let ids_clear = all_ids.clone();
                left_controls.push(Self::batch_chip(
                    "batch-clear-page",
                    l("清空本页", "Clear"),
                    false,
                    cx,
                    cx.listener(move |this, _, _, cx| {
                        this.model
                            .update(cx, |m, cx| m.set_selected(&ids_clear, false, cx));
                    }),
                ));
            }
        }

        // Right cluster: Sort pills + Expand/Collapse All
        let mut sort_pills: Vec<AnyElement> = vec![Self::batch_chip(
            "sort-size",
            l("按大小", "Size"),
            self.sort_by == SortBy::Size,
            cx,
            cx.listener(|this, _, _, cx| {
                this.sort_by = SortBy::Size;
                cx.notify();
            }),
        )];
        if has_dates {
            sort_pills.push(Self::batch_chip(
                "sort-oldest",
                l("最久未用", "Oldest"),
                self.sort_by == SortBy::Oldest,
                cx,
                cx.listener(|this, _, _, cx| {
                    this.sort_by = SortBy::Oldest;
                    cx.notify();
                }),
            ));
        }
        sort_pills.push(Self::batch_chip(
            "sort-name",
            l("按名称", "Name"),
            self.sort_by == SortBy::Name,
            cx,
            cx.listener(|this, _, _, cx| {
                this.sort_by = SortBy::Name;
                cx.notify();
            }),
        ));

        let expand_ids = visible_thing_ids.clone();
        let expand_btn = Self::batch_chip(
            "batch-expand-toggle",
            if all_expanded {
                l("全部收起", "Collapse All")
            } else {
                l("全部展开", "Expand All")
            },
            false,
            cx,
            cx.listener(move |this, _, _, cx| {
                if all_expanded {
                    for id in &expand_ids {
                        this.expanded.remove(id);
                    }
                } else {
                    for id in &expand_ids {
                        this.expanded.insert(id.clone());
                    }
                }
                cx.notify();
            }),
        );

        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .px(px(10.))
            .py(px(6.))
            .mb(px(14.))
            .rounded(px(RADIUS_WELL))
            .bg(glass_batch_bar_bg(cx))
            .border_1()
            .border_color(glass_border_color(cx))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.))
                    .children(left_controls),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .children(sort_pills)
                    .child(
                        div()
                            .w(px(1.))
                            .h(px(14.))
                            .mx(px(3.))
                            .bg(glass_border_color(cx)),
                    )
                    .child(expand_btn),
            )
            .into_any_element()
    }

    fn header(&self, occupied: u64, reclaimable: u64, cx: &App) -> AnyElement {
        let big = if self.kind == ThingKind::AppData || self.kind == ThingKind::App {
            occupied
        } else {
            reclaimable
        };
        let cap = match self.kind {
            ThingKind::AppData => l("被应用数据占用", "used by app data"),
            ThingKind::App => l("被应用和它们的数据占用", "used by apps and their data"),
            ThingKind::Browser => l("缓存可以腾出", "of cache can go"),
            ThingKind::LargeFile => l(
                "移到废纸篓、清倒后可以腾出",
                "freed once moved to the Trash and emptied",
            ),
            _ => l("可以腾出", "reclaimable"),
        };
        let blurb = match self.kind {
            ThingKind::Project => l(
                "很久没动的项目，它们的依赖和构建产物可以先删掉，源码和 git 不碰；要接着做时运行一条命令就能装回来。",
                "Projects you haven't touched in a while: their dependencies and build output can go. Source and git stay; one command brings them back.",
            ),
            ThingKind::Media => l(
                "渲染视频时生成的中间帧。只有找到了对应成片（帧数和成片时长 × 帧率吻合）的才会勾选。",
                "Frames rendered on the way to a video. Only folders whose final video was found (frame count matches duration × fps) are selected.",
            ),
            ThingKind::DevCache => l(
                "各种工具的下载缓存。能用工具自己的清理命令就用它，它最清楚哪些还在用。",
                "Download caches of developer tools. When a tool has its own cleanup command we use it: it knows what is still in use.",
            ),
            ThingKind::Model => l(
                "本地模型。删掉以后可以重新下载，默认都不勾。",
                "Local models. They can be downloaded again; nothing is preselected.",
            ),
            ThingKind::App => l(
                "装在「应用程序」里的应用，连同它们放在资源库里的数据。可以整个卸载（应用和数据一起进废纸篓，能放回），也可以保留应用、只删它会自己重建的缓存。打开着的应用不会动，默认都不勾。",
                "Apps in Applications, with the data they keep in your Library. Uninstall one (the app and its data go to the Trash, where you can put them back), or keep it and delete only the caches it rebuilds. Apps that are open are left alone; nothing is preselected.",
            ),
            ThingKind::AppData => l(
                "这些数据属于各个应用，直接删会出问题。这里告诉你在应用里怎么清。",
                "This data belongs to apps and must be cleaned from inside them. Here's how.",
            ),
            ThingKind::LargeFile => l(
                "个人文件夹里别处没列出的大文件：安装包、视频、磁盘映像、压缩包、模型权重…（资源库和以点开头的文件夹属于应用和工具，不在这里）。它们是你的文件：都不勾，选中的移到废纸篓，可以放回；git 跟踪的不列出。",
                "Big files in your home folder that nothing else lists: installers, videos, disk images, archives, model weights… (your Library and dot folders belong to apps and tools, so they're left out). They're your files: nothing is ticked, and what you pick goes to the Trash, where you can put it back. Files git tracks aren't listed.",
            ),
            ThingKind::Browser => l(
                "浏览器记下的浏览记录、下载记录、Cookie、表单内容和上次的标签页。清掉的记录找不回来，所以都不勾；浏览器开着时不动它，先退出再清。保存的密码、书签、地址、银行卡和扩展一律不碰。",
                "What browsers remember: history, downloads, cookies, form entries and your last tabs. Erased records can't be brought back, so nothing is ticked, and a browser that's open is left alone: quit it first. Saved passwords, bookmarks, addresses, cards and extensions are never touched.",
            ),
            ThingKind::System => String::new(),
        };

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pb(px(16.))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(10.))
                            .child(big_number_bytes(big, px(40.), cx))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(cap),
                            ),
                    )
                    .child(
                        div().w(px(230.)).child(
                            Input::new(&self.input)
                                .small()
                                .cleanable(true)
                                .prefix(icon_px(
                                    IconName::Search,
                                    px(14.),
                                    cx.theme().muted_foreground,
                                )),
                        ),
                    ),
            )
            .child(
                div()
                    .text_sm()
                    .line_height(px(20.))
                    .text_color(cx.theme().muted_foreground)
                    .child(blurb),
            )
            .into_any_element()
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
            .when(all, |d| d.child(icon_px(IconName::Check, px(11.), white())))
            .when(some, |d| {
                d.child(div().w(px(8.)).h(px(2.)).rounded_full().bg(white()))
            })
            .on_click(on_click)
            .into_any_element()
    }

    fn thing_row(
        &self,
        t: &Thing,
        selection: &HashSet<String>,
        demo: bool,
        helper_state: (bool, bool),
        last: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = cx.theme().mode.is_dark();
        let expanded = self.expanded.contains(&t.id);
        let selectable: Vec<&ReclaimItem> =
            t.items.iter().filter(|i| i.tier < Tier::Guide).collect();
        let selected_count = selectable
            .iter()
            .filter(|i| selection.contains(&i.id))
            .count();
        let sel_bytes: u64 = selectable
            .iter()
            .filter(|i| selection.contains(&i.id))
            .map(|i| i.estimate)
            .sum();
        let color = kind_color(t.kind);

        let subtitle = {
            let mut parts: Vec<String> = Vec::new();
            if let Some(d) = t.last_active {
                parts.push(if t.kind == ThingKind::App {
                    l(
                        &format!("打开于 {}", ago(Some(d), now())),
                        &format!("opened {}", ago(Some(d), now())),
                    )
                } else {
                    format!(
                        "{} {}{}",
                        l("活跃于", "active"),
                        ago(Some(d), now()),
                        t.activity_source
                            .as_ref()
                            .map(|s| format!(" · {s}"))
                            .unwrap_or_default()
                    )
                });
            }
            if let Some(p) = &t.path {
                parts.push(tilde(p));
            }
            if t.kind == ThingKind::LargeFile
                && let Some(d) = &t.detail
            {
                parts.push(d.clone());
            }
            parts.join(" · ")
        };

        let detail_pill = t
            .detail
            .as_ref()
            .filter(|_| {
                matches!(
                    t.kind,
                    ThingKind::Project | ThingKind::App | ThingKind::Browser
                )
            })
            .cloned();
        let reclaim = t.reclaimable();
        let display_total = if t.kind == ThingKind::AppData {
            t.bytes
        } else {
            reclaim
        };
        let ids: Vec<String> = selectable.iter().map(|i| i.id.clone()).collect();
        let all_selected = !selectable.is_empty() && selected_count == selectable.len();
        let some_selected = selected_count > 0 && selected_count < selectable.len();

        let group_check: AnyElement = if selectable.is_empty() {
            div()
                .size(px(18.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(icon_px(IconName::Info, px(14.), rgb(0x30d0c0).into()))
                .into_any_element()
        } else {
            let ids_click = ids.clone();
            Self::tri_checkbox(
                format!("gcheck-{}", t.id),
                all_selected,
                some_selected,
                rgb(0x007aff),
                cx,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.model
                        .update(cx, |m, cx| m.set_selected(&ids_click, !all_selected, cx));
                }),
            )
        };

        let leading_icon: Option<AnyElement> = match t.kind {
            ThingKind::App => Some(app_icon_tile(&t.path, &t.title, px(22.), demo)),
            ThingKind::Browser => {
                let app_path = t.items.iter().find_map(|i| i.app.clone());
                let fallback = t.title.split('·').next().map(str::trim).unwrap_or(&t.title);
                if app_path.is_some() || demo {
                    Some(app_icon_tile(&app_path, fallback, px(22.), demo))
                } else {
                    Some(
                        div()
                            .size(px(22.))
                            .flex_shrink_0()
                            .rounded(px(5.5))
                            .bg(if dark {
                                white().opacity(0.08)
                            } else {
                                black().opacity(0.05)
                            })
                            .border_1()
                            .border_color(glass_hairline_color(cx))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(icon_px(
                                IconName::Globe,
                                px(13.),
                                cx.theme().muted_foreground,
                            ))
                            .into_any_element(),
                    )
                }
            }
            ThingKind::LargeFile => Some(
                div()
                    .size(px(22.))
                    .flex_shrink_0()
                    .rounded(px(5.5))
                    .bg(color.opacity(0.14))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon_px(large_file_icon(&t.id), px(13.), color.into()))
                    .into_any_element(),
            ),
            _ => None,
        };

        let reveal_path = t.path.clone().filter(|_| !demo);
        let id_expand = t.id.clone();
        let row_hover = glass_row_hover_bg(cx);

        let header_row = div()
            .id(ElementId::Name(format!("thing-{}", t.id).into()))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .px(px(16.))
            .py(px(11.))
            .cursor_pointer()
            .hover(move |d| {
                d.bg(if dark {
                    white().opacity(0.04)
                } else {
                    black().opacity(0.025)
                })
            })
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_expand(&id_expand, cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(group_check)
                    .when_some(leading_icon, |d, ic| d.child(ic))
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
                                    .child(t.title.clone()),
                            )
                            .when_some(detail_pill, |d, pill| {
                                d.child(
                                    div()
                                        .text_size(px(10.5))
                                        .line_height(px(14.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .px(px(6.))
                                        .py(px(1.))
                                        .rounded(px(5.))
                                        .bg(rgb(0x5e5ce6).opacity(if dark { 0.20 } else { 0.12 }))
                                        .text_color(rgb(0x5e5ce6))
                                        .flex_shrink_0()
                                        .child(pill),
                                )
                            })
                            .when(!subtitle.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_size(px(12.))
                                        .text_color(cx.theme().muted_foreground)
                                        .truncate()
                                        .child(subtitle),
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
                    .when(sel_bytes > 0 && sel_bytes < display_total, |d| {
                        d.child(
                            tabular_div()
                                .text_size(px(11.5))
                                .text_color(cx.theme().primary)
                                .child(l(
                                    &format!("已选 {}", fmt_bytes(sel_bytes)),
                                    &format!("{} selected", fmt_bytes(sel_bytes)),
                                )),
                        )
                    })
                    .when(
                        sel_bytes == 0
                            && t.kind != ThingKind::AppData
                            && t.kind != ThingKind::LargeFile
                            && t.bytes != reclaim,
                        |d| {
                            d.child(
                                tabular_div()
                                    .text_size(px(11.5))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(l(
                                        &format!("占用 {}", fmt_bytes(t.bytes)),
                                        &format!("uses {}", fmt_bytes(t.bytes)),
                                    )),
                            )
                        },
                    )
                    .when_some(reveal_path, |d, p| {
                        d.child(
                            div()
                                .id(ElementId::Name(format!("rev-t-{}", t.id).into()))
                                .size(px(24.))
                                .rounded(px(RADIUS_CHIP))
                                .flex()
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .opacity(0.55)
                                .hover(move |d| d.opacity(1.0).bg(row_hover))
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
                        tabular_div()
                            .min_w(px(64.))
                            .text_right()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(fmt_bytes(display_total)),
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
            );

        let mut leaves: Vec<AnyElement> = Vec::new();
        if expanded {
            if (t.kind == ThingKind::AppData || t.kind == ThingKind::DevCache)
                && let Some(d) = &t.detail
            {
                leaves.push(
                    div()
                        .pl(px(46.))
                        .pr(px(16.))
                        .pb(px(6.))
                        .text_xs()
                        .line_height(px(18.))
                        .text_color(cx.theme().muted_foreground)
                        .child(d.clone())
                        .into_any_element(),
                );
            }
            if t.kind != ThingKind::AppData {
                for item in &t.items {
                    leaves.push(self.item_row(t, item, selection, demo, helper_state, cx));
                }
            }
        }

        div()
            .flex()
            .flex_col()
            .when(!last, |d| {
                d.border_b_1().border_color(glass_hairline_color(cx))
            })
            .child(header_row)
            .when(expanded && !leaves.is_empty(), |d| {
                d.child(div().pb(px(6.)).flex().flex_col().children(leaves))
            })
            .into_any_element()
    }

    fn item_row(
        &self,
        parent: &Thing,
        item: &ReclaimItem,
        selection: &HashSet<String>,
        demo: bool,
        helper_state: (bool, bool),
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lf_icon = (parent.kind == ThingKind::LargeFile).then(|| large_file_icon(&parent.id));
        let on = selection.contains(&item.id);
        let is_guide = item.tier == Tier::Guide;
        let restore = item
            .restore
            .as_ref()
            .map(|r| format!("{}{r}", l(" · 恢复：", " · restore: ")))
            .unwrap_or_default();
        let (helper_on, helper_available) = helper_state;
        let pw_warn = disk_core::recognizers::app::AppRecognizer::password_warning();
        let warnings: Vec<String> = item
            .warnings
            .iter()
            .filter_map(|w| {
                if *w == pw_warn {
                    if helper_on {
                        return None;
                    }
                    return Some(if helper_available {
                        format!(
                            "{w}{}",
                            l(
                                "；在设置里可以改成只确认一次",
                                "; Settings can make that a one-time approval"
                            )
                        )
                    } else {
                        w.clone()
                    });
                }
                Some(w.clone())
            })
            .collect();

        // App uninstall & cache data paths (each individually clickable to reveal in Finder).
        let app_data_section: Option<AnyElement> = if item.app.is_some() {
            let all_paths: Vec<String> = if item.action.is_trash_only() {
                // Skip the `.app` bundle itself; list its Library data folders/files.
                Executor::paths(&item.action).into_iter().skip(1).collect()
            } else {
                Executor::paths(&item.action)
            };
            if all_paths.is_empty() {
                None
            } else {
                let show_all = self.expanded_app_data.contains(&item.id);
                let shown: Vec<String> = if show_all {
                    all_paths.clone()
                } else {
                    all_paths.iter().take(5).cloned().collect()
                };
                let remaining = all_paths.len().saturating_sub(shown.len());
                let tree = self.model.read(cx).tree.clone();
                let item_id = item.id.clone();
                let path_hover = glass_row_hover_bg(cx);
                let primary_color = cx.theme().primary;
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .pt(px(3.))
                        .children(shown.into_iter().enumerate().map(|(pidx, p)| {
                            let sz = tree
                                .as_ref()
                                .and_then(|tr| tr.find(&p).map(|n| tr.size(n)))
                                .filter(|&b| b >= 1_000_000)
                                .map(fmt_bytes);
                            let reveal_p = (!demo).then(|| p.clone());
                            div()
                                .id(ElementId::Name(
                                    format!("appdata-path-{}-{pidx}", item.id).into(),
                                ))
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .px(px(5.))
                                .py(px(2.))
                                .ml(px(-5.))
                                .rounded(px(5.))
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground.opacity(0.85))
                                .when(reveal_p.is_some(), |d| {
                                    let p_click = p.clone();
                                    d.cursor_pointer()
                                        .hover(move |d| d.bg(path_hover).text_color(primary_color))
                                        .on_click(move |_, _, cx| {
                                            cx.stop_propagation();
                                            crate::platform::reveal_in_finder(&p_click);
                                        })
                                })
                                .child(icon_px(
                                    IconName::FolderOpen,
                                    px(11.),
                                    cx.theme().muted_foreground.opacity(0.65),
                                ))
                                .child(div().min_w_0().truncate().child(tilde(&p)))
                                .when_some(sz, |d, s| {
                                    d.child(
                                        tabular_div()
                                            .flex_shrink_0()
                                            .text_color(cx.theme().muted_foreground.opacity(0.9))
                                            .child(s),
                                    )
                                })
                                .into_any_element()
                        }))
                        .when(remaining > 0, |d| {
                            d.child(
                                div()
                                    .id(ElementId::Name(format!("appdata-more-{item_id}").into()))
                                    .text_size(px(11.))
                                    .text_color(cx.theme().primary)
                                    .cursor_pointer()
                                    .pt(px(2.))
                                    .child(l(
                                        &format!("还有 {remaining} 处…"),
                                        &format!("{remaining} more…"),
                                    ))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.expanded_app_data.insert(item_id.clone());
                                        cx.notify();
                                    })),
                            )
                        })
                        .into_any_element(),
                )
            }
        } else {
            None
        };

        let toggle_item = item.clone();
        // Omit the right-side Finder button when the parent header already reveals the same path.
        let reveal_path = item
            .path
            .clone()
            .filter(|p| !demo && parent.path.as_deref() != Some(p.as_str()));
        let item_hover = glass_row_hover_bg(cx);

        div()
            .id(ElementId::Name(format!("item-{}", item.id).into()))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .pl(px(46.))
            .pr(px(16.))
            .py(px(7.))
            .rounded(px(7.))
            .when(!is_guide, |d| {
                d.cursor_pointer()
                    .hover(move |d| d.bg(item_hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.model.update(cx, |m, cx| m.toggle(&toggle_item, cx));
                    }))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(px(10.))
                    // Checkbox indicator (18×18 rounded(5), matching SystemScan leaf rows).
                    .child(
                        div().pt(px(1.)).child(
                            div()
                                .size(px(18.))
                                .flex_shrink_0()
                                .rounded(px(5.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(!is_guide && on, |d| {
                                    d.bg(rgb(0x007aff)).child(icon_px(
                                        IconName::Check,
                                        px(11.),
                                        white(),
                                    ))
                                })
                                .when(!is_guide && !on, |d| {
                                    d.border_1()
                                        .border_color(cx.theme().muted_foreground.opacity(0.45))
                                }),
                        ),
                    )
                    // Optional large-file thumbnail (decoded off the UI main thread).
                    .when_some(lf_icon, |d, ic| {
                        d.child(file_thumbnail(
                            &item.path,
                            px(30.),
                            ic,
                            kind_color(ThingKind::LargeFile),
                            cx,
                        ))
                    })
                    // Label, tier pill, reason, path, app data paths, warnings.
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
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .line_height(px(16.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("{}{restore}", item.reason)),
                            )
                            .when_some(item.path.clone().filter(|_| item.app.is_none()), |d, p| {
                                let p_click = p.clone();
                                let primary_color = cx.theme().primary;
                                d.child(
                                    div()
                                        .id(ElementId::Name(
                                            format!("item-path-{}", item.id).into(),
                                        ))
                                        .flex()
                                        .items_center()
                                        .gap(px(5.))
                                        .px(px(5.))
                                        .py(px(1.5))
                                        .ml(px(-5.))
                                        .rounded(px(5.))
                                        .text_size(px(11.))
                                        .text_color(cx.theme().muted_foreground.opacity(0.8))
                                        .when(!demo, |d| {
                                            d.cursor_pointer()
                                                .hover(move |d| {
                                                    d.bg(item_hover).text_color(primary_color)
                                                })
                                                .on_click(move |_, _, cx| {
                                                    cx.stop_propagation();
                                                    crate::platform::reveal_in_finder(&p_click);
                                                })
                                        })
                                        .child(div().min_w_0().truncate().child(tilde(&p))),
                                )
                            })
                            .when_some(app_data_section, |d, sec| d.child(sec))
                            .children(warnings.into_iter().map(|w| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .pt(px(1.))
                                    .child(icon_px(
                                        IconName::TriangleAlert,
                                        px(12.),
                                        rgb(0xff9f0a).into(),
                                    ))
                                    .child(
                                        div().text_size(px(11.)).text_color(rgb(0xff9f0a)).child(w),
                                    )
                                    .into_any_element()
                            })),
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
                                .id(ElementId::Name(format!("rev-i-{}", item.id).into()))
                                .size(px(24.))
                                .rounded(px(RADIUS_CHIP))
                                .flex()
                                .items_center()
                                .justify_center()
                                .opacity(0.55)
                                .hover(move |d| d.opacity(1.0).bg(item_hover))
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
                        tabular_div()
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
}

impl Render for CategoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let zh = disk_core::fmt::is_chinese();
        if zh != self.last_zh {
            self.last_zh = zh;
            self.input.update(cx, |inp, cx| {
                inp.set_placeholder(l("搜索", "Search"), window, cx)
            });
        }
        let q = self.query.trim().to_lowercase();
        let (
            things,
            all_things,
            selection,
            plan,
            occupied,
            reclaimable,
            demo,
            phase,
            helper_state,
        ) = {
            let m = self.model.read(cx);
            let mut things: Vec<Thing> = m
                .things_slice()
                .iter()
                .filter(|t| {
                    t.kind == self.kind
                        && (q.is_empty()
                            || t.title.to_lowercase().contains(&q)
                            || t.path
                                .as_deref()
                                .is_some_and(|p| p.to_lowercase().contains(&q))
                            || t.items.iter().any(|i| i.label.to_lowercase().contains(&q)))
                })
                .cloned()
                .collect();
            let helper_state = m
                .helper
                .as_ref()
                .map(|h| {
                    let h = h.read(cx);
                    (h.state == crate::helper::State::On, h.available)
                })
                .unwrap_or((false, false));
            match self.sort_by {
                SortBy::Size => {
                    things.sort_by_cached_key(|t| {
                        (std::cmp::Reverse(t.reclaimable()), std::cmp::Reverse(t.bytes))
                    });
                }
                SortBy::Oldest => {
                    things.sort_by_cached_key(|t| {
                        (
                            t.last_active.is_none(),
                            t.last_active.map(f64::to_bits).unwrap_or(u64::MAX),
                            std::cmp::Reverse(t.reclaimable()),
                        )
                    });
                }
                SortBy::Name => {
                    things.sort_by_cached_key(|t| {
                        (t.title.to_lowercase(), std::cmp::Reverse(t.reclaimable()))
                    });
                }
            }
            (
                things,
                if self.show_selected_drawer {
                    m.things()
                } else {
                    Vec::new()
                },
                m.selection.clone(),
                m.plan(),
                m.occupied(self.kind),
                m.reclaimable(self.kind),
                m.is_demo(),
                m.phase.clone(),
                helper_state,
            )
        };

        let kind = self.kind;
        let wait_reason = match &phase {
            Phase::Idle => None,
            Phase::Loading | Phase::Scanning { .. } | Phase::Recognizing(_) => Some(l(
                "正在更新启动盘的扫描结果，完成后可清理",
                "Updating the startup disk scan. Cleanup will be available when it finishes.",
            )),
            Phase::Cleaning { .. } => Some(l(
                "请等待当前清理结束",
                "Waiting for the current cleanup to finish.",
            )),
        };

        let mut rows: Vec<AnyElement> = vec![self.header(occupied, reclaimable, cx)];
        if things.is_empty() {
            rows.push(
                div()
                    .py(px(48.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(icon_px(
                        IconName::Search,
                        px(24.),
                        cx.theme().muted_foreground.opacity(0.5),
                    ))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(if q.is_empty() {
                                l("这一类目前没有内容", "Nothing found in this category")
                            } else {
                                l("没有匹配的项目", "No matching items")
                            }),
                    )
                    .into_any_element(),
            );
        } else {
            let thing_count = things.len();
            let thing_rows: Vec<AnyElement> = things
                .iter()
                .enumerate()
                .map(|(idx, t)| {
                    self.thing_row(
                        t,
                        &selection,
                        demo,
                        helper_state,
                        idx + 1 == thing_count,
                        cx,
                    )
                })
                .collect();
            let accent = kind_color(kind);
            let selectable_ids: Vec<String> = things
                .iter()
                .flat_map(|t| t.items.iter())
                .filter(|i| i.tier < Tier::Guide)
                .map(|i| i.id.clone())
                .collect();
            let cat_sel_count = selectable_ids
                .iter()
                .filter(|id| selection.contains(id.as_str()))
                .count();
            let cat_all_sel = !selectable_ids.is_empty() && cat_sel_count == selectable_ids.len();
            let cat_some_sel = cat_sel_count > 0 && !cat_all_sel;
            let cat_sel_bytes: u64 = things
                .iter()
                .flat_map(|t| t.items.iter())
                .filter(|i| i.tier < Tier::Guide && selection.contains(&i.id))
                .map(|i| i.estimate)
                .sum();
            let cat_total: u64 = things
                .iter()
                .map(|t| {
                    if kind == ThingKind::AppData {
                        t.bytes
                    } else {
                        t.reclaimable()
                    }
                })
                .sum();
            let cat_meta = if kind == ThingKind::AppData {
                l(
                    &format!("{thing_count} 项 · {}", fmt_bytes(cat_total)),
                    &format!("{thing_count} items · {}", fmt_bytes(cat_total)),
                )
            } else {
                l(
                    &format!(
                        "已选 {} / {}",
                        fmt_bytes(cat_sel_bytes),
                        fmt_bytes(cat_total)
                    ),
                    &format!("{} / {}", fmt_bytes(cat_sel_bytes), fmt_bytes(cat_total)),
                )
            };
            let allow_header_all = !selectable_ids.is_empty()
                && !matches!(
                    kind,
                    ThingKind::App | ThingKind::Browser | ThingKind::LargeFile
                );
            let ids_header_click = selectable_ids.clone();

            rows.push(self.batch_bar(&things, &selection, cx));
            rows.push(
                card_surface(cx)
                    .rounded(px(RADIUS_CARD))
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(10.))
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
                                    .gap(px(10.))
                                    .child(module_icon_well(kind_icon(kind), accent, cx))
                                    .child(
                                        div()
                                            .text_size(px(14.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .child(kind.title()),
                                    )
                                    .child(meta_pill(
                                        l(
                                            &format!("{thing_count} 项"),
                                            &format!("{thing_count} items"),
                                        ),
                                        cx,
                                    )),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .child(meta_pill(cat_meta, cx))
                                    .when(allow_header_all, |d| {
                                        d.child(Self::tri_checkbox(
                                            format!("cat-cchk-{kind:?}"),
                                            cat_all_sel,
                                            cat_some_sel,
                                            accent,
                                            cx,
                                            cx.listener(move |this, _, _, cx| {
                                                this.model.update(cx, |m, cx| {
                                                    m.set_selected(
                                                        &ids_header_click,
                                                        !cat_all_sel,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        ))
                                    }),
                            ),
                    )
                    .child(
                        recessed_well(cx)
                            .overflow_hidden()
                            .flex()
                            .flex_col()
                            .children(thing_rows),
                    )
                    .into_any_element(),
            );
        }

        let sel_count = plan.items.len();
        let show_drawer = self.show_selected_drawer && sel_count > 0;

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
                    .id("category-body")
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .max_w(px(1080.))
                            .px(px(32.))
                            .pt(px(22.))
                            .pb(px(36.))
                            .children(rows),
                    ),
            )
            // Expandable selected items drawer above the selection bar.
            .when(kind != ThingKind::AppData && show_drawer, |d| {
                let clear_all_ids: Vec<String> = selection.iter().cloned().collect();
                d.child(
                    div()
                        .border_t_1()
                        .border_color(glass_border_color(cx))
                        .bg(glass_bottom_bar_bg(cx))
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
                                                        .id("clear-all-sel-drawer")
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
                                                                        &clear_all_ids,
                                                                        false,
                                                                        cx,
                                                                    );
                                                                });
                                                            },
                                                        )),
                                                )
                                                .child(
                                                    div()
                                                        .id("close-sel-drawer")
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
                                    px(220.),
                                    cx,
                                )),
                        ),
                )
            })
            // Pinned modern bottom selection bar.
            .when(kind != ThingKind::AppData, |d| {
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
                        .bg(glass_bottom_bar_bg(cx))
                        .child(
                            div()
                                .id("sel-summary-toggle")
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
                                    tabular_div()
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
                                    d.when_some(wait_reason.clone(), |d, reason| {
                                        d.child(
                                            div()
                                                .text_xs()
                                                .text_color(cx.theme().muted_foreground)
                                                .child(reason),
                                        )
                                    })
                                })
                                .child(
                                    Button::new("category-clean")
                                        .primary()
                                        .rounded(px(999.))
                                        .label(l("清理…", "Clean Up…"))
                                        .disabled(sel_count == 0 || wait_reason.is_some())
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.show_selected_drawer = false;
                                            this.model.update(cx, |m, cx| {
                                                m.confirm_clean_up(None, None, cx);
                                            });
                                        })),
                                ),
                        ),
                )
            })
    }
}
