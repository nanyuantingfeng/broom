//! The Clean Up confirmation sheet: grouped by action type before anything runs.

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{bytes as fmt_bytes, l, tilde};
use disk_core::model::{ReclaimAction, ReclaimItem, Tier};

use crate::app_model::AppModel;
use crate::views::components::{glass_modal_surface, recessed_well, tabular_div};

pub fn clean_sheet(model: &Entity<AppModel>, cx: &App) -> impl IntoElement {
    let m = model.read(cx);
    let plan = m.clean_plan(cx);
    let group_of: std::collections::HashMap<String, String> = m
        .disk_things(cx)
        .iter()
        .flat_map(|t| t.items.iter().map(|i| (i.id.clone(), t.title.clone())))
        .collect();
    let focus = m.clean_focus.clone();
    let disk_name = m
        .clean_disk
        .as_ref()
        .map(|d| d.read(cx).volume.name.clone());
    let title = match &disk_name {
        Some(d) => l(
            &format!("清理「{d}」上的 {} 项", plan.items.len()),
            &format!("Clean up {} items on “{d}”", plan.items.len()),
        ),
        None => l(
            &format!("清理 {} 项", plan.items.len()),
            &format!("Clean up {} items", plan.items.len()),
        ),
    };

    let erase: Vec<&ReclaimItem> = plan
        .items
        .iter()
        .filter(|i| i.tier == Tier::Erase)
        .collect();
    let uninstall: Vec<&ReclaimItem> = plan
        .items
        .iter()
        .filter(|i| i.app.is_some() && i.action.is_trash_only())
        .collect();
    let rest: Vec<&ReclaimItem> = plan
        .items
        .iter()
        .filter(|i| !(i.app.is_some() && i.action.is_trash_only()) && i.tier != Tier::Erase)
        .collect();
    let is_delete = |i: &&ReclaimItem| {
        matches!(
            i.action,
            ReclaimAction::Delete { .. } | ReclaimAction::DeleteAll { .. }
        ) || matches!(&i.action, ReclaimAction::Compound { .. } if !i.action.is_trash_only())
    };
    let groups: Vec<(String, String, Vec<&ReclaimItem>)> = vec![
        (
            l("永久清除浏览器记录", "Erase browser records"),
            l(
                "清掉就找不回来；浏览器开着的会跳过",
                "gone for good; skipped while the browser is open",
            ),
            erase,
        ),
        (
            l("卸载应用", "Uninstall apps"),
            l(
                "应用和它的数据移到废纸篓，可以放回",
                "each app and its data go to the Trash; you can put them back",
            ),
            uninstall,
        ),
        (
            l("直接删除", "Delete"),
            l(
                "能重新生成，恢复方法记在日志里",
                "rebuildable; restore steps are logged",
            ),
            rest.iter().copied().filter(is_delete).collect(),
        ),
        (
            l("运行工具自带的清理命令", "Run the tool's own cleanup"),
            l(
                "工具自己知道哪些还在用",
                "the tool knows what is still in use",
            ),
            rest.iter()
                .copied()
                .filter(|i| matches!(i.action, ReclaimAction::Command { .. }))
                .collect(),
        ),
        (
            l("移到废纸篓", "Move to Trash"),
            l(
                "你的文件，可以从废纸篓找回",
                "your files; recoverable from the Trash",
            ),
            rest.iter()
                .copied()
                .filter(|i| i.action.is_trash_only())
                .collect(),
        ),
    ];

    let mut group_rows: Vec<AnyElement> = Vec::new();
    for (name, note, items) in groups.into_iter().filter(|(_, _, items)| !items.is_empty()) {
        let mut rows: Vec<AnyElement> = Vec::new();
        for i in items {
            let where_ = i
                .path
                .as_ref()
                .map(|p| tilde(p))
                .or_else(|| group_of.get(&i.id).cloned());
            let mark = focus.as_deref() == Some(i.id.as_str());
            rows.push(
                div()
                    .id(ElementId::Name(format!("sh-{}", i.id).into()))
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .py(px(5.))
                    .px(px(8.))
                    .rounded(px(6.))
                    .when(mark, |d| d.bg(cx.theme().primary.opacity(0.14)))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .whitespace_nowrap()
                            .child(i.label.clone()),
                    )
                    .when_some(where_, |d, w| {
                        d.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .truncate()
                                .child(w),
                        )
                    })
                    .when(i.path.is_none() && !group_of.contains_key(&i.id), |d| {
                        d.child(div().flex_1())
                    })
                    .child(
                        tabular_div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .flex_shrink_0()
                            .child(crate::views::components::amount(i)),
                    )
                    .into_any_element(),
            );
        }
        group_rows.push(
            recessed_well(cx)
                .p(px(10.))
                .flex()
                .flex_col()
                .gap(px(4.))
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(8.))
                        .px(px(8.))
                        .pb(px(2.))
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(cx.theme().foreground)
                                .child(name),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(cx.theme().muted_foreground)
                                .child(note),
                        ),
                )
                .children(rows)
                .into_any_element(),
        );
    }

    let model = model.clone();
    glass_modal_surface(cx)
        .flex()
        .flex_col()
        .gap(px(16.))
        .p(px(24.))
        .w(px(580.))
        .max_w_full()
        .rounded(px(18.))
        .child(
            div()
                .flex()
                .items_baseline()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(cx.theme().foreground)
                        .child(title),
                )
                .child(
                    tabular_div()
                        .text_base()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().muted_foreground)
                        .child(l(
                            &format!("约腾出 {}", fmt_bytes(plan.freed)),
                            &format!("≈ {}", fmt_bytes(plan.freed)),
                        )),
                ),
        )
        .child(
            div()
                .max_h(px(360.))
                .w_full()
                .overflow_y_scrollbar()
                .id("sheet-scroll")
                .child(
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(14.))
                        .py(px(2.))
                        .children(group_rows),
                ),
        )
        .child(
            div()
                .text_xs()
                .line_height(px(17.))
                .text_color(cx.theme().muted_foreground)
                .child(l(
                    "iCloud、照片、git 跟踪的文件、正在运行的程序和打开着的应用在用的东西不会被碰。执行前每一项都会再检查一遍。",
                    "iCloud, Photos, git-tracked files, and open apps are protected. Every item is checked again before anything is removed.",
                )),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap(px(10.))
                .pt(px(4.))
                .child(
                    Button::new("cancel")
                        .outline()
                        .rounded(px(999.))
                        .label(l("取消", "Cancel"))
                        .on_click({
                            let model = model.clone();
                            move |_, _, cx| {
                                model.update(cx, |m, cx| m.close_confirm(cx));
                            }
                        }),
                )
                .child(
                    Button::new("clean-go")
                        .primary()
                        .rounded(px(999.))
                        .label(l("清理", "Clean Up"))
                        .on_click(move |_, _, cx| {
                            model.update(cx, |m, cx| {
                                m.close_confirm(cx);
                                m.clean(cx);
                            });
                        }),
                ),
        )
}
