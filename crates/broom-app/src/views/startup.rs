//! macOS Startup & Login Items manager: grouped by application with live status pills,
//! per-group and per-item switches, search/filter/sort bar, and click-to-reveal in Finder
//! (jumping straight to the parent folder and selecting the exact `.plist` or `.app` file).

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Disableable as _, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{l, tilde};
use disk_core::startup::{StartupGroup, StartupItem, StartupStatus};

use crate::app_model::AppModel;
use crate::views::components::{
    card_surface, glass_batch_bar_bg, glass_border_color, glass_row_hover_bg, icon_px,
    recessed_well, tabular_div,
};
use crate::views::thumbnail::app_icon_tile;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Filter {
    All,
    Enabled,
    Disabled,
    Broken,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortBy {
    App,
    Status,
}

pub struct StartupView {
    pub model: Entity<AppModel>,
    expanded: HashSet<String>,
    initialized_expand: bool,
    filter: Filter,
    sort_by: SortBy,
    query: String,
    input: Entity<InputState>,
    last_zh: bool,
}

impl StartupView {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(l("搜索启动项或应用", "Search startup items"))
        });
        cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.query = input.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        StartupView {
            model,
            expanded: HashSet::new(),
            initialized_expand: false,
            filter: Filter::All,
            sort_by: SortBy::App,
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

    fn filter_chip(
        id: &'static str,
        label: String,
        count: Option<usize>,
        active: bool,
        cx: &App,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        let dark = cx.theme().mode.is_dark();
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(5.))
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
            .when_some(count, |d, n| {
                d.child(
                    tabular_div()
                        .px(px(5.5))
                        .py(px(0.5))
                        .rounded(px(5.))
                        .bg(if active {
                            cx.theme().primary.opacity(if dark { 0.26 } else { 0.16 })
                        } else if dark {
                            white().opacity(0.09)
                        } else {
                            black().opacity(0.055)
                        })
                        .text_size(px(10.5))
                        .line_height(px(14.))
                        .child(n.to_string()),
                )
            })
            .on_click(on_click)
            .into_any_element()
    }

    fn status_pill(status: StartupStatus, dark: bool) -> AnyElement {
        let (bg, fg) = match status {
            StartupStatus::AllOn => (
                rgb(0x34c759).opacity(0.16),
                if dark { rgb(0x30d158) } else { rgb(0x249c45) },
            ),
            StartupStatus::Partial => (
                rgb(0xff9f0a).opacity(0.16),
                if dark { rgb(0xff9f0a) } else { rgb(0xc97600) },
            ),
            StartupStatus::AllOff => (rgb(0x8e8e93).opacity(0.16), rgb(0x8e8e93)),
        };
        div()
            .px(px(9.))
            .py(px(2.5))
            .rounded_full()
            .bg(bg)
            .text_size(px(11.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(fg)
            .flex_shrink_0()
            .child(status.label())
            .into_any_element()
    }

    fn render_item_row(
        &self,
        item: &StartupItem,
        busy: bool,
        demo: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = cx.theme().mode.is_dark();
        let path_reveal = item.path.clone();
        let path_btn = item.path.clone();
        let item_toggle = item.clone();
        let is_login = item.kind.is_login_item();
        let hover_bg = glass_row_hover_bg(cx);

        let leading: AnyElement = if is_login {
            app_icon_tile(&item.app_path, &item.label, px(22.), demo)
        } else {
            div()
                .size(px(22.))
                .rounded(px(5.))
                .bg(if dark {
                    white().opacity(0.07)
                } else {
                    black().opacity(0.05)
                })
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(icon_px(
                    IconName::FileBox,
                    px(13.),
                    cx.theme().muted_foreground,
                ))
                .into_any_element()
        };

        div()
            .id(ElementId::Name(format!("st-item-{}", item.id).into()))
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .pl(px(46.))
            .pr(px(16.))
            .py(px(8.5))
            .rounded(px(8.))
            .cursor_pointer()
            .hover(move |d| d.bg(hover_bg))
            // Clicking the item row directly jumps to its directory and selects the file in Finder.
            .on_click(move |_, _, _| {
                if !demo {
                    crate::platform::reveal_in_finder(&path_reveal);
                }
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(leading)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(1.5))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .child(
                                        div()
                                            .text_size(px(13.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(item.file_name.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(10.5))
                                            .px(px(6.))
                                            .py(px(1.))
                                            .rounded(px(5.))
                                            .bg(if dark {
                                                white().opacity(0.07)
                                            } else {
                                                black().opacity(0.05)
                                            })
                                            .text_color(cx.theme().muted_foreground)
                                            .flex_shrink_0()
                                            .child(item.kind.badge()),
                                    )
                                    .when(item.broken, |d| {
                                        d.child(
                                            div()
                                                .text_size(px(10.5))
                                                .font_weight(FontWeight::MEDIUM)
                                                .px(px(6.))
                                                .py(px(1.))
                                                .rounded(px(5.))
                                                .bg(rgb(0xff9f0a).opacity(0.16))
                                                .text_color(rgb(0xff9f0a))
                                                .flex_shrink_0()
                                                .child(l("已失效", "Broken")),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().muted_foreground)
                                    .truncate()
                                    .child(tilde(&item.path)),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .flex_shrink_0()
                    .child(
                        div()
                            .id(ElementId::Name(format!("st-loc-{}", item.id).into()))
                            .size(px(26.))
                            .rounded(px(6.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(0.6)
                            .hover(move |d| d.opacity(1.0).bg(hover_bg))
                            .child(icon_px(
                                IconName::FolderOpen,
                                px(14.),
                                cx.theme().muted_foreground,
                            ))
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                if !demo {
                                    crate::platform::reveal_in_finder(&path_btn);
                                }
                            }),
                    )
                    .child(
                        // Stop propagation so toggling the switch doesn't trigger Finder reveal.
                        div()
                            .id(ElementId::Name(format!("st-sw-wrap-{}", item.id).into()))
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(
                                Switch::new(ElementId::Name(format!("st-sw-{}", item.id).into()))
                                    .checked(item.enabled)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, on, _, cx| {
                                        this.model.update(cx, |m, cx| {
                                            m.toggle_startup_item(item_toggle.clone(), *on, cx);
                                        });
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_group_card(
        &self,
        group: &StartupGroup,
        busy_ids: &HashSet<String>,
        demo: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dark = cx.theme().mode.is_dark();
        let expanded = self.expanded.contains(&group.id);
        let status = group.status();
        let any_on = group.enabled_count() > 0;
        let group_busy = group.items.iter().any(|i| busy_ids.contains(&i.id));
        let group_id = group.id.clone();
        let group_items_for_switch = group.items.clone();

        let group_icon: AnyElement = if group.app_path.is_some() {
            app_icon_tile(&group.app_path, &group.title, px(30.), demo)
        } else {
            div()
                .size(px(30.))
                .rounded(px(8.))
                .bg(if dark {
                    white().opacity(0.08)
                } else {
                    black().opacity(0.055)
                })
                .border_1()
                .border_color(glass_border_color(cx))
                .flex()
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(icon_px(
                    IconName::FileBox,
                    px(16.),
                    cx.theme().muted_foreground,
                ))
                .into_any_element()
        };

        let login_items: Vec<&StartupItem> = group
            .items
            .iter()
            .filter(|i| i.kind.is_login_item())
            .collect();
        let bg_items: Vec<&StartupItem> = group
            .items
            .iter()
            .filter(|i| !i.kind.is_login_item())
            .collect();

        let mut body_rows: Vec<AnyElement> = Vec::new();
        if expanded {
            if !login_items.is_empty() {
                body_rows.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .pl(px(46.))
                        .pr(px(18.))
                        .pt(px(8.))
                        .pb(px(3.))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().muted_foreground)
                                .child(l("应用启动项", "Login Items")),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground)
                                .child(l(
                                    &format!("{} 项", login_items.len()),
                                    &format!("{} items", login_items.len()),
                                )),
                        )
                        .into_any_element(),
                );
                for it in login_items {
                    body_rows.push(self.render_item_row(it, busy_ids.contains(&it.id), demo, cx));
                }
            }
            if !bg_items.is_empty() {
                body_rows.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .pl(px(46.))
                        .pr(px(18.))
                        .pt(px(8.))
                        .pb(px(3.))
                        .child(
                            div()
                                .text_size(px(11.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().muted_foreground)
                                .child(l("后台服务项", "Background Services")),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground)
                                .child(l(
                                    &format!("{} 项", bg_items.len()),
                                    &format!("{} items", bg_items.len()),
                                )),
                        )
                        .into_any_element(),
                );
                for it in bg_items {
                    body_rows.push(self.render_item_row(it, busy_ids.contains(&it.id), demo, cx));
                }
            }
        }

        card_surface(cx)
            .rounded(px(13.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(ElementId::Name(format!("st-grp-{}", group.id).into()))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px(px(16.))
                    .py(px(12.))
                    .cursor_pointer()
                    .hover(|d| {
                        d.bg(if dark {
                            white().opacity(0.04)
                        } else {
                            black().opacity(0.025)
                        })
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_expand(&group_id, cx)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(11.))
                            .child(group_icon)
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(10.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .text_size(px(14.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(cx.theme().foreground)
                                            .truncate()
                                            .child(group.title.clone()),
                                    )
                                    .child(Self::status_pill(status, dark)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(16.))
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id(ElementId::Name(format!("st-gsw-wrap-{}", group.id).into()))
                                    .on_click(|_, _, cx| cx.stop_propagation())
                                    .child(
                                        Switch::new(ElementId::Name(
                                            format!("st-gsw-{}", group.id).into(),
                                        ))
                                        .checked(any_on)
                                        .disabled(group_busy)
                                        .on_click(
                                            cx.listener(move |this, on, _, cx| {
                                                this.model.update(cx, |m, cx| {
                                                    m.toggle_startup_group(
                                                        group_items_for_switch.clone(),
                                                        *on,
                                                        cx,
                                                    );
                                                });
                                            }),
                                        ),
                                    ),
                            )
                            .child(
                                tabular_div()
                                    .min_w(px(50.))
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .gap(px(5.))
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(l(
                                        &format!("{} 项", group.items.len()),
                                        &format!("{} items", group.items.len()),
                                    ))
                                    .child(icon_px(
                                        if expanded {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::ChevronDown
                                        },
                                        px(14.),
                                        cx.theme().muted_foreground,
                                    )),
                            ),
                    ),
            )
            .when(expanded, |d| {
                d.child(
                    div().px(px(10.)).pb(px(10.)).child(
                        recessed_well(cx)
                            .py(px(6.))
                            .flex()
                            .flex_col()
                            .children(body_rows),
                    ),
                )
            })
            .into_any_element()
    }
}

impl Render for StartupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let zh = disk_core::fmt::is_chinese();
        if zh != self.last_zh {
            self.last_zh = zh;
            self.input.update(cx, |inp, cx| {
                inp.set_placeholder(l("搜索启动项或应用", "Search startup items"), window, cx);
            });
        }
        let (all_groups, loading, busy_ids, error, demo) = {
            let m = self.model.read(cx);
            (
                m.startup_groups.clone(),
                m.startup_loading,
                m.startup_busy_ids.clone(),
                m.startup_error.clone(),
                m.is_demo(),
            )
        };

        if !self.initialized_expand && !all_groups.is_empty() {
            self.initialized_expand = true;
            for g in all_groups.iter().take(2) {
                self.expanded.insert(g.id.clone());
            }
        }

        let total_items: usize = all_groups.iter().map(|g| g.items.len()).sum();
        let enabled_items: usize = all_groups.iter().map(StartupGroup::enabled_count).sum();
        let broken_items: usize = all_groups.iter().map(StartupGroup::broken_count).sum();

        let q = self.query.trim().to_lowercase();
        let mut filtered: Vec<StartupGroup> = all_groups
            .into_iter()
            .filter_map(|mut g| {
                let group_matches = q.is_empty() || g.title.to_lowercase().contains(&q);
                g.items.retain(|it| {
                    let match_filter = match self.filter {
                        Filter::All => true,
                        Filter::Enabled => it.enabled,
                        Filter::Disabled => !it.enabled,
                        Filter::Broken => it.broken,
                    };
                    let match_query = group_matches
                        || it.file_name.to_lowercase().contains(&q)
                        || it.label.to_lowercase().contains(&q)
                        || it.path.to_lowercase().contains(&q);
                    match_filter && match_query
                });
                (!g.items.is_empty()).then_some(g)
            })
            .collect();

        match self.sort_by {
            SortBy::App => {
                filtered.sort_by(|a, b| {
                    let au = a.id == "unknown";
                    let bu = b.id == "unknown";
                    bu.cmp(&au)
                        .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                });
            }
            SortBy::Status => {
                filtered.sort_by(|a, b| {
                    b.enabled_count()
                        .cmp(&a.enabled_count())
                        .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                });
            }
        }

        let visible_ids: Vec<String> = filtered.iter().map(|g| g.id.clone()).collect();
        let all_expanded =
            !visible_ids.is_empty() && visible_ids.iter().all(|id| self.expanded.contains(id));

        let cards: Vec<AnyElement> = filtered
            .iter()
            .map(|g| self.render_group_card(g, &busy_ids, demo, cx))
            .collect();

        div()
            .size_full()
            .overflow_y_scrollbar()
            .id("startup-scroll")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(14.))
                    .max_w(px(1060.))
                    .w_full()
                    .px(px(32.))
                    .pt(px(22.))
                    .pb(px(36.))
                    // Header: metrics, search, actions.
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .flex()
                                            .items_baseline()
                                            .gap(px(10.))
                                            .child(
                                                div()
                                                    .text_size(px(28.))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(cx.theme().foreground)
                                                    .child(l(
                                                        &format!("{enabled_items} 项已开启"),
                                                        &format!("{enabled_items} enabled"),
                                                    )),
                                            )
                                            .child(
                                                div()
                                                    .text_sm()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(l(
                                                        &format!("共 {total_items} 项开机启动项"),
                                                        &format!("of {total_items} startup items"),
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(l(
                                                "点击任意条目即可在访达中定位目录并选中文件；关闭后保留原配置，可随时重新开启。",
                                                "Click any entry to reveal and select its file in Finder; disabling keeps the plist intact so you can re-enable it anytime.",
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
                                        Button::new("st-open-sys")
                                            .outline()
                                            .small()
                                            .label(l("系统登录项", "System Settings"))
                                            .on_click(|_, _, _| crate::helper::open_login_items()),
                                    )
                                    .child(
                                        Button::new("st-refresh")
                                            .outline()
                                            .small()
                                            .icon(IconName::RotateCw)
                                            .disabled(loading)
                                            .tooltip(l("刷新启动项列表", "Refresh startup items"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.model.update(cx, |m, cx| {
                                                    m.refresh_startup_items(cx);
                                                });
                                            })),
                                    ),
                            ),
                    )
                    // Error banner (e.g. cancelled admin auth or launchctl error).
                    .when_some(error, |d, err| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_3()
                                .px(px(14.))
                                .py(px(9.))
                                .rounded(px(10.))
                                .bg(rgb(0xff453a).opacity(0.12))
                                .border_1()
                                .border_color(rgb(0xff453a).opacity(0.28))
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(cx.theme().danger)
                                        .child(err),
                                )
                                .child(
                                    div()
                                        .id("st-dismiss-err")
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .cursor_pointer()
                                        .child(l("关闭", "Dismiss"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.model.update(cx, |m, cx| {
                                                m.startup_error = None;
                                                cx.notify();
                                            });
                                        })),
                                ),
                        )
                    })
                    // Filter / Sort / Expand-all glass toolbar.
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px(px(10.))
                            .py(px(6.))
                            .rounded(px(10.))
                            .bg(glass_batch_bar_bg(cx))
                            .border_1()
                            .border_color(glass_border_color(cx))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(Self::filter_chip(
                                        "st-f-all",
                                        l("全部", "All"),
                                        Some(total_items),
                                        self.filter == Filter::All,
                                        cx,
                                        cx.listener(|this, _, _, cx| {
                                            this.filter = Filter::All;
                                            cx.notify();
                                        }),
                                    ))
                                    .child(Self::filter_chip(
                                        "st-f-on",
                                        l("已开启", "Enabled"),
                                        Some(enabled_items),
                                        self.filter == Filter::Enabled,
                                        cx,
                                        cx.listener(|this, _, _, cx| {
                                            this.filter = Filter::Enabled;
                                            cx.notify();
                                        }),
                                    ))
                                    .child(Self::filter_chip(
                                        "st-f-off",
                                        l("已关闭", "Disabled"),
                                        Some(total_items.saturating_sub(enabled_items)),
                                        self.filter == Filter::Disabled,
                                        cx,
                                        cx.listener(|this, _, _, cx| {
                                            this.filter = Filter::Disabled;
                                            cx.notify();
                                        }),
                                    ))
                                    .when(broken_items > 0, |d| {
                                        d.child(Self::filter_chip(
                                            "st-f-broken",
                                            l("已失效", "Broken"),
                                            Some(broken_items),
                                            self.filter == Filter::Broken,
                                            cx,
                                            cx.listener(|this, _, _, cx| {
                                                this.filter = Filter::Broken;
                                                cx.notify();
                                            }),
                                        ))
                                    }),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(Self::filter_chip(
                                        "st-s-app",
                                        l("按应用", "By App"),
                                        None,
                                        self.sort_by == SortBy::App,
                                        cx,
                                        cx.listener(|this, _, _, cx| {
                                            this.sort_by = SortBy::App;
                                            cx.notify();
                                        }),
                                    ))
                                    .child(Self::filter_chip(
                                        "st-s-status",
                                        l("按状态", "By Status"),
                                        None,
                                        self.sort_by == SortBy::Status,
                                        cx,
                                        cx.listener(|this, _, _, cx| {
                                            this.sort_by = SortBy::Status;
                                            cx.notify();
                                        }),
                                    ))
                                    .child(
                                        div()
                                            .w(px(1.))
                                            .h(px(14.))
                                            .mx(px(3.))
                                            .bg(glass_border_color(cx)),
                                    )
                                    .child(Self::filter_chip(
                                        "st-expand-all",
                                        if all_expanded {
                                            l("全部收起", "Collapse All")
                                        } else {
                                            l("全部展开", "Expand All")
                                        },
                                        None,
                                        false,
                                        cx,
                                        cx.listener(move |this, _, _, cx| {
                                            if all_expanded {
                                                for id in &visible_ids {
                                                    this.expanded.remove(id);
                                                }
                                            } else {
                                                for id in &visible_ids {
                                                    this.expanded.insert(id.clone());
                                                }
                                            }
                                            cx.notify();
                                        }),
                                    )),
                            ),
                    )
                    // Loading / Empty / Group cards.
                    .when(loading && cards.is_empty(), |d| {
                        d.child(
                            div()
                                .py(px(60.))
                                .flex()
                                .flex_col()
                                .items_center()
                                .gap_3()
                                .child(Spinner::new().with_size(Size::Medium).color(cx.theme().primary))
                                .child(
                                    div()
                                        .text_sm()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(l("正在读取开机启动项…", "Scanning startup items…")),
                                ),
                        )
                    })
                    .when(!loading && cards.is_empty(), |d| {
                        d.child(
                            div()
                                .py(px(60.))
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
                                        .child(l("没有匹配的启动项", "No matching startup items")),
                                ),
                        )
                    })
                    .when(!cards.is_empty(), |d| {
                        d.child(div().flex().flex_col().gap(px(12.)).children(cards))
                    }),
            )
    }
}
