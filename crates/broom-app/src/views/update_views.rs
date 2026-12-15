//! Bottom of the sidebar, while a newer version is on offer.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::l;

use crate::updater::{State, Updater};
use crate::views::components::{card_surface, icon_px};

/// The sidebar's card about a newer version.
pub fn update_card(updater: &Entity<Updater>, cx: &App) -> impl IntoElement {
    let u = updater.read(cx);
    let Some(r) = u.release().cloned() else {
        return div().into_any_element();
    };
    let blocker = u.blocker.clone();
    let problem = u.problem.clone();
    let relaunch_pending = u.relaunch_pending;
    let state = u.state.clone();
    let status = match &state {
        State::Available(_) => {
            if blocker.is_none() {
                l("还没下载", "Not downloaded yet")
            } else {
                l("这里没法自己更新", "Can't update itself here")
            }
        }
        State::Downloading(_) => l("正在下载…", "Downloading…"),
        State::Ready(_, _) => l("已下载，重新打开即更新", "Downloaded. Relaunch to update."),
        State::Installing(_) => l("正在安装…", "Installing…"),
        State::Installed(_) => {
            if relaunch_pending {
                l(
                    "等当前的扫描或清理结束后重新打开",
                    "Relaunches when the current scan or cleanup ends",
                )
            } else {
                l(
                    "已装好，重新打开就能用",
                    "Installed. Relaunch to start using it.",
                )
            }
        }
        State::Idle => String::new(),
    };
    let busy = matches!(state, State::Downloading(_) | State::Installing(_))
        || (matches!(state, State::Installed(_)) && relaunch_pending);
    let action_title = if blocker.is_some() {
        l("打开下载页", "Open Download Page")
    } else {
        match &state {
            State::Ready(_, _) => l("重新打开并更新", "Relaunch to Update"),
            State::Installed(_) => l("重新打开", "Relaunch"),
            _ => l("更新", "Update"),
        }
    };
    let page = r.page.clone();

    card_surface(cx)
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(crate::views::components::RADIUS_CARD))
        .child(
            div()
                .flex()
                .items_start()
                .gap(px(8.))
                .child(
                    div()
                        .mt(px(2.))
                        .size(px(24.))
                        .rounded(px(7.))
                        .bg(cx.theme().primary.opacity(0.14))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_shrink_0()
                        .child(icon_px(IconName::Download, px(13.), cx.theme().primary)),
                )
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .child(l(
                                    &format!("新版本 {}", r.version),
                                    &format!("Version {}", r.version),
                                )),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(cx.theme().muted_foreground)
                                .child(status),
                        ),
                ),
        )
        .when_some(problem, |d, p| {
            d.child(div().text_size(px(11.)).text_color(rgb(0xff9f0a)).child(p))
        })
        .child(if busy {
            div()
                .flex()
                .items_center()
                .justify_center()
                .py_1()
                .child(
                    Spinner::new()
                        .with_size(Size::XSmall)
                        .color(cx.theme().primary),
                )
                .into_any_element()
        } else {
            let updater = updater.clone();
            Button::new("update")
                .primary()
                .small()
                .rounded(px(999.))
                .label(action_title)
                .w_full()
                .on_click(move |_, _, cx| updater.update(cx, |u, cx| u.update(cx)))
                .into_any_element()
        })
        .child(
            div()
                .id("whatsnew")
                .text_size(px(11.))
                .text_color(cx.theme().primary)
                .cursor_pointer()
                .hover(|d| d.opacity(0.8))
                .child(l("更新内容", "What's New"))
                .on_click(move |_, _, _| {
                    crate::platform::open_url(&page);
                }),
        )
        .into_any_element()
}
