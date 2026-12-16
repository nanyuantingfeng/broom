//! AI Agent Sessions organizer & cleanup view:
//! Groups local AI coding agent sessions (Claude Code, Codex, Antigravity, Pi, OpenCode,
//! Cline, Roo Code, Cursor, Windsurf, Zed) by Agent, by Project (cross-agent), by Orphans
//! (deleted workspaces), or by Companion Bloat (snapshots/logs/uploads slimming), with
//! active-session protection, tri-state batch selection, and Trash-recoverable cleanup.

use std::collections::{BTreeMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Disableable as _, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::agent_sessions::{
    AgentKind, AgentSessionEntry, AgentSessionsReport, SessionEntryKind, short_project_name,
};
use disk_core::fmt::{ago, bytes as fmt_bytes, l, now, tilde};

use crate::app_model::{AppModel, Phase};
use crate::views::components::{
    RADIUS_CARD, RADIUS_CHIP, RADIUS_TILE, RADIUS_WELL, big_number_bytes, card_surface,
    glass_batch_bar_bg, glass_border_color, glass_bottom_bar_bg, glass_hairline_color,
    glass_row_hover_bg, icon_px, meta_pill, micro_tile, module_icon_well, recessed_well,
    segmented_item, segmented_track, tabular_div,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ViewTab {
    ByAgent,
    ByProject,
    Orphans,
    Companion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortMode {
    Size,
    Recent,
}

struct SessionGroup {
    id: String,
    title: String,
    subtitle: Option<String>,
    accent: Rgba,
    is_orphan_group: bool,
    entries: Vec<AgentSessionEntry>,
}

impl SessionGroup {
    fn total_bytes(&self, companion_tab: bool) -> u64 {
        self.entries
            .iter()
            .map(|e| display_bytes(e, companion_tab))
            .sum()
    }
}

fn display_bytes(e: &AgentSessionEntry, companion_tab: bool) -> u64 {
    if companion_tab && e.entry_kind == SessionEntryKind::Session {
        e.slim_item.as_ref().map_or(e.companion_bytes, |s| s.bytes)
    } else {
        e.bytes
    }
}

fn target_item_id(e: &AgentSessionEntry, companion_tab: bool) -> Option<&str> {
    if e.is_active {
        return None;
    }
    if companion_tab && e.entry_kind == SessionEntryKind::Session {
        e.slim_item.as_ref().map(|s| s.id.as_str())
    } else {
        Some(e.item.id.as_str())
    }
}

pub struct AgentSessionsView {
    pub model: Entity<AppModel>,
    tab: ViewTab,
    sort: SortMode,
    expanded_groups: HashSet<String>,
    query: String,
    input: Entity<InputState>,
    last_zh: bool,
}

impl AgentSessionsView {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(l(
                "搜索会话标题、项目路径或 Agent…",
                "Search sessions, projects, or agents…",
            ))
        });
        cx.subscribe(&input, |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.query = input.read(cx).value().to_string();
                cx.notify();
            }
        })
        .detach();
        AgentSessionsView {
            model,
            tab: ViewTab::ByAgent,
            sort: SortMode::Size,
            expanded_groups: HashSet::new(),
            query: String::new(),
            input,
            last_zh: disk_core::fmt::is_chinese(),
        }
    }

    fn toggle_group(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.expanded_groups.contains(id) {
            self.expanded_groups.remove(id);
        } else {
            self.expanded_groups.insert(id.to_string());
        }
        cx.notify();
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

    fn toolbar_chip(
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
            .rounded(px(RADIUS_CHIP))
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .flex_shrink_0()
            .when(active, |d| {
                d.bg(cx.theme().primary.opacity(if dark { 0.24 } else { 0.14 }))
                    .text_color(cx.theme().primary)
                    .border_1()
                    .border_color(cx.theme().primary.opacity(0.32))
            })
            .when(!active, |d| {
                d.text_color(cx.theme().muted_foreground)
                    .border_1()
                    .border_color(transparent_black())
                    .hover(move |d| {
                        d.bg(if dark {
                            white().opacity(0.08)
                        } else {
                            black().opacity(0.045)
                        })
                        .text_color(cx.theme().foreground)
                    })
            })
            .on_click(on_click)
            .child(label)
            .into_any_element()
    }

    fn tag_pill(label: String, color: Rgba, dark: bool) -> AnyElement {
        div()
            .px(px(6.))
            .py(px(1.5))
            .rounded(px(5.))
            .flex_shrink_0()
            .text_size(px(10.5))
            .font_weight(FontWeight::MEDIUM)
            .bg(color.opacity(if dark { 0.20 } else { 0.12 }))
            .border_1()
            .border_color(color.opacity(if dark { 0.34 } else { 0.24 }))
            .text_color(color)
            .child(label)
            .into_any_element()
    }

    fn kpi_tile(
        icon: IconName,
        tint: Rgba,
        label: String,
        value: String,
        sub: String,
        cx: &App,
    ) -> AnyElement {
        micro_tile(cx)
            .flex_1()
            .min_w(px(130.))
            .p(px(11.))
            .flex()
            .items_center()
            .gap(px(10.))
            .child(module_icon_well(icon, tint, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(label),
                    )
                    .child(
                        tabular_div()
                            .text_size(px(14.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .truncate()
                            .child(value),
                    )
                    .child(
                        tabular_div()
                            .text_size(px(10.5))
                            .text_color(cx.theme().muted_foreground.opacity(0.85))
                            .truncate()
                            .child(sub),
                    ),
            )
            .into_any_element()
    }

    fn build_groups(&self, report: &AgentSessionsReport) -> Vec<SessionGroup> {
        let q = self.query.trim().to_lowercase();
        let companion_tab = self.tab == ViewTab::Companion;

        let filtered: Vec<AgentSessionEntry> = report
            .entries
            .iter()
            .filter(|e| {
                let tab_match = match self.tab {
                    ViewTab::ByAgent | ViewTab::ByProject => true,
                    ViewTab::Orphans => e.is_orphan(),
                    ViewTab::Companion => {
                        e.entry_kind == SessionEntryKind::Companion || e.slim_item.is_some()
                    }
                };
                if !tab_match {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                e.title.to_lowercase().contains(&q)
                    || e.agent.title().to_lowercase().contains(&q)
                    || e.project_path
                        .as_deref()
                        .is_some_and(|p| p.to_lowercase().contains(&q))
                    || e.subtitle
                        .as_deref()
                        .is_some_and(|s| s.to_lowercase().contains(&q))
            })
            .cloned()
            .collect();

        let mut groups: Vec<SessionGroup> = match self.tab {
            ViewTab::ByAgent | ViewTab::Companion => {
                let mut map: BTreeMap<usize, Vec<AgentSessionEntry>> = BTreeMap::new();
                for e in filtered {
                    let idx = AgentKind::ALL
                        .iter()
                        .position(|a| *a == e.agent)
                        .unwrap_or(0);
                    map.entry(idx).or_default().push(e);
                }
                map.into_iter()
                    .map(|(idx, entries)| {
                        let agent = AgentKind::ALL[idx];
                        let subtitle = if companion_tab {
                            Some(l(
                                "仅清理日志、快照与大附件，保留对话文本",
                                "Cleans logs, snapshots & uploads while keeping transcripts",
                            ))
                        } else {
                            let sessions = entries
                                .iter()
                                .filter(|e| e.entry_kind == SessionEntryKind::Session)
                                .count();
                            let comp = entries.len().saturating_sub(sessions);
                            Some(if comp > 0 {
                                l(
                                    &format!("{sessions} 条会话 · {comp} 项附属缓存"),
                                    &format!("{sessions} sessions · {comp} companion items"),
                                )
                            } else {
                                l(
                                    &format!("{sessions} 条会话"),
                                    &format!("{sessions} sessions"),
                                )
                            })
                        };
                        SessionGroup {
                            id: format!("agent:{}", agent.id()),
                            title: agent.title().to_string(),
                            subtitle,
                            accent: rgb(agent.accent_rgb()),
                            is_orphan_group: false,
                            entries,
                        }
                    })
                    .collect()
            }
            ViewTab::ByProject | ViewTab::Orphans => {
                let mut map: BTreeMap<String, Vec<AgentSessionEntry>> = BTreeMap::new();
                for e in filtered {
                    let key = if e.entry_kind == SessionEntryKind::Companion {
                        "__companion__".to_string()
                    } else {
                        e.project_path
                            .clone()
                            .unwrap_or_else(|| "__unassigned__".to_string())
                    };
                    map.entry(key).or_default().push(e);
                }
                map.into_iter()
                    .map(|(key, entries)| {
                        if key == "__companion__" {
                            SessionGroup {
                                id: "proj:__companion__".into(),
                                title: l("全局附属缓存与日志", "Global Companion Caches & Logs"),
                                subtitle: Some(l(
                                    "跨项目共享的快照、日志与临时文件",
                                    "Cross-project snapshots, logs, and temp files",
                                )),
                                accent: rgb(0x06b6d4),
                                is_orphan_group: false,
                                entries,
                            }
                        } else if key == "__unassigned__" {
                            SessionGroup {
                                id: "proj:__unassigned__".into(),
                                title: l("未绑定项目的会话", "Unassigned Sessions"),
                                subtitle: Some(l(
                                    "未记录工作目录或全局发起的对话",
                                    "Sessions without a recorded workspace path",
                                )),
                                accent: rgb(0x8e8e93),
                                is_orphan_group: false,
                                entries,
                            }
                        } else {
                            let is_orphan = entries.iter().any(AgentSessionEntry::is_orphan);
                            SessionGroup {
                                id: format!("proj:{key}"),
                                title: short_project_name(&key),
                                subtitle: Some(tilde(&key)),
                                accent: if is_orphan {
                                    rgb(0xf59e0b)
                                } else {
                                    rgb(0x0a84ff)
                                },
                                is_orphan_group: is_orphan,
                                entries,
                            }
                        }
                    })
                    .collect()
            }
        };

        // Sort entries within each group
        for g in &mut groups {
            match self.sort {
                SortMode::Size => g
                    .entries
                    .sort_by_key(|e| std::cmp::Reverse(display_bytes(e, companion_tab))),
                SortMode::Recent => g.entries.sort_by(|a, b| {
                    b.modified
                        .partial_cmp(&a.modified)
                        .unwrap_or(std::cmp::Ordering::Equal)
                }),
            }
        }

        // Precompute per-group sort keys once (O(E)) instead of recomputing inside O(G log G) comparator.
        let mut keyed: Vec<(SessionGroup, u64, f64)> = groups
            .into_iter()
            .map(|g| {
                let total = g.total_bytes(companion_tab);
                let max_mod = g.entries.iter().map(|e| e.modified).fold(0.0f64, f64::max);
                (g, total, max_mod)
            })
            .collect();
        keyed.sort_by(|(a, a_bytes, a_mod), (b, b_bytes, b_mod)| {
            let orphan_ord = if self.tab == ViewTab::ByProject {
                b.is_orphan_group.cmp(&a.is_orphan_group)
            } else {
                std::cmp::Ordering::Equal
            };
            orphan_ord.then_with(|| match self.sort {
                SortMode::Size => b_bytes.cmp(a_bytes),
                SortMode::Recent => b_mod
                    .partial_cmp(a_mod)
                    .unwrap_or(std::cmp::Ordering::Equal),
            })
        });

        keyed.into_iter().map(|(g, _, _)| g).collect()
    }
}

impl Render for AgentSessionsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let cur_zh = disk_core::fmt::is_chinese();
        if self.last_zh != cur_zh {
            self.last_zh = cur_zh;
            self.input.update(cx, |state, cx| {
                state.set_placeholder(
                    l(
                        "搜索会话标题、项目路径或 Agent…",
                        "Search sessions, projects, or agents…",
                    ),
                    window,
                    cx,
                );
            });
        }

        let dark = cx.theme().mode.is_dark();
        let now_ts = now();
        let (loading, report, selection, clean_busy) = {
            let m = self.model.read(cx);
            (
                m.agent_sessions_loading,
                m.agent_sessions.clone(),
                m.agent_sessions_selection.clone(),
                m.clean_run.is_some()
                    || matches!(m.phase, Phase::Cleaning { .. })
                    || m.agent_sessions_loading,
            )
        };

        // Compute total selected count & bytes across the whole report (avoiding double-counting slim + full).
        let (sel_count, sel_bytes) = report.as_ref().map_or((0usize, 0u64), |r| {
            let mut count = 0usize;
            let mut bytes = 0u64;
            for e in &r.entries {
                if e.is_active {
                    continue;
                }
                if selection.contains(&e.item.id) {
                    count += 1;
                    bytes = bytes.saturating_add(e.item.estimate);
                } else if let Some(slim) = &e.slim_item
                    && selection.contains(&slim.id)
                {
                    count += 1;
                    bytes = bytes.saturating_add(slim.estimate);
                }
            }
            (count, bytes)
        });

        let companion_tab = self.tab == ViewTab::Companion;

        let body: AnyElement = if loading && report.is_none() {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(Spinner::new().with_size(Size::Large).color(rgb(0x8b5cf6).into()))
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().foreground)
                        .child(l("正在扫描本地 AI Agent 会话…", "Scanning local AI Agent sessions…")),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(l(
                            "仅读取轻量元数据，绝不修改配置、密钥、Skills 或活跃会话",
                            "Reads lightweight metadata only; never touches configs, tokens, skills, or active sessions",
                        )),
                )
                .into_any_element()
        } else if let Some(rep) = report {
            let total_bytes = rep.total_bytes();
            let session_count = rep.session_count();
            let orphan_count = rep.orphan_count();
            let orphan_bytes = rep.orphan_bytes();
            let companion_bytes = rep.companion_bytes();
            let active_count = rep.active_count();

            let groups = self.build_groups(&rep);

            // Collect selectable IDs on the current view + quick-filter targets across the report
            let visible_ids: Vec<String> = groups
                .iter()
                .flat_map(|g| g.entries.iter())
                .filter_map(|e| target_item_id(e, companion_tab).map(str::to_string))
                .collect();
            let visible_selected = visible_ids
                .iter()
                .filter(|id| selection.contains(id.as_str()))
                .count();
            let all_visible_selected =
                !visible_ids.is_empty() && visible_selected == visible_ids.len();

            let orphan_ids: Vec<String> = rep
                .entries
                .iter()
                .filter(|e| !e.is_active && e.is_orphan())
                .map(|e| e.item.id.clone())
                .collect();
            let old_30d_ids: Vec<String> = rep
                .entries
                .iter()
                .filter(|e| !e.is_active && e.is_older_than_days(now_ts, 30))
                .map(|e| e.item.id.clone())
                .collect();
            let companion_ids: Vec<String> = rep
                .entries
                .iter()
                .filter(|e| !e.is_active)
                .filter_map(|e| {
                    if e.entry_kind == SessionEntryKind::Companion {
                        Some(e.item.id.clone())
                    } else {
                        e.slim_item.as_ref().map(|s| s.id.clone())
                    }
                })
                .collect();

            let all_group_ids: Vec<String> = groups.iter().map(|g| g.id.clone()).collect();
            let all_expanded = !all_group_ids.is_empty()
                && all_group_ids
                    .iter()
                    .all(|id| self.expanded_groups.contains(id));

            // Segmented control for ViewTab
            let tab_defs = [
                (ViewTab::ByAgent, l("按工具", "By Agent")),
                (ViewTab::ByProject, l("按项目", "By Project")),
                (
                    ViewTab::Orphans,
                    if orphan_count > 0 {
                        l(
                            &format!("孤儿会话 ({orphan_count})"),
                            &format!("Orphans ({orphan_count})"),
                        )
                    } else {
                        l("孤儿会话", "Orphans")
                    },
                ),
                (ViewTab::Companion, l("附属瘦身", "Companion")),
            ];
            let tab_items: Vec<AnyElement> = tab_defs
                .into_iter()
                .map(|(t, label)| {
                    let picked = self.tab == t;
                    segmented_item(
                        format!("agent-tab-{t:?}"),
                        label,
                        picked,
                        cx,
                        cx.listener(move |this, _, _, cx| {
                            this.tab = t;
                            cx.notify();
                        }),
                    )
                })
                .collect();
            let tabs_bar = segmented_track(tab_items, cx);

            // Render group cards
            let mut group_cards: Vec<AnyElement> = Vec::with_capacity(groups.len());
            for g in groups {
                let expanded = self.expanded_groups.contains(&g.id);
                let g_bytes = g.total_bytes(companion_tab);
                let g_selectable_ids: Vec<String> = g
                    .entries
                    .iter()
                    .filter_map(|e| target_item_id(e, companion_tab).map(str::to_string))
                    .collect();
                let g_sel = g_selectable_ids
                    .iter()
                    .filter(|id| selection.contains(id.as_str()))
                    .count();
                let g_all = !g_selectable_ids.is_empty() && g_sel == g_selectable_ids.len();
                let g_some = g_sel > 0 && !g_all;

                let gid_toggle = g.id.clone();
                let g_ids_click = g_selectable_ids.clone();
                let accent = g.accent;

                let mut rows: Vec<AnyElement> = Vec::new();
                if expanded {
                    let row_count = g.entries.len();
                    for (idx, entry) in g.entries.iter().enumerate() {
                        let last = idx + 1 == row_count;
                        let row_bytes = display_bytes(entry, companion_tab);
                        let target_id = target_item_id(entry, companion_tab).map(str::to_string);
                        let checked = target_id
                            .as_deref()
                            .is_some_and(|id| selection.contains(id));
                        let slim_checked = !companion_tab
                            && entry
                                .slim_item
                                .as_ref()
                                .is_some_and(|s| selection.contains(&s.id));

                        let agent_accent = rgb(entry.agent.accent_rgb());
                        let reveal_path = entry.item.path.clone();

                        let mut meta_parts: Vec<String> = Vec::new();
                        if let Some(proj) = &entry.project_path {
                            meta_parts.push(tilde(proj));
                        } else if let Some(sub) = &entry.subtitle {
                            meta_parts.push(sub.clone());
                        } else if let Some(p) = &entry.item.path {
                            meta_parts.push(tilde(p));
                        }
                        if entry.modified > 0.0 {
                            meta_parts.push(ago(Some(entry.modified), now_ts));
                        }
                        let meta_line = meta_parts.join(" · ");

                        let slim_pill: Option<AnyElement> = if !companion_tab && !entry.is_active {
                            entry.slim_item.as_ref().map(|slim| {
                                let slim_id = slim.id.clone();
                                let full_id = entry.item.id.clone();
                                let slim_bytes = slim.bytes;
                                let is_on = slim_checked;
                                div()
                                    .id(ElementId::Name(format!("slim-{}", slim.id).into()))
                                    .px(px(7.))
                                    .py(px(2.5))
                                    .rounded(px(6.))
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .when(is_on, |d| {
                                        d.bg(rgb(0x10b981).opacity(if dark { 0.24 } else { 0.14 }))
                                            .border_1()
                                            .border_color(rgb(0x10b981).opacity(0.45))
                                            .text_color(rgb(0x10b981))
                                    })
                                    .when(!is_on, |d| {
                                        d.bg(if dark {
                                            white().opacity(0.06)
                                        } else {
                                            black().opacity(0.04)
                                        })
                                        .border_1()
                                        .border_color(glass_hairline_color(cx))
                                        .text_color(cx.theme().muted_foreground)
                                        .hover(|d| d.text_color(cx.theme().foreground))
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.model.update(cx, |m, cx| {
                                            if is_on {
                                                m.apply_agent_sessions_selection(
                                                    &[],
                                                    std::slice::from_ref(&slim_id),
                                                    cx,
                                                );
                                            } else {
                                                // Selecting slim-only unticks whole-session deletion to stay explicit
                                                m.apply_agent_sessions_selection(
                                                    std::slice::from_ref(&slim_id),
                                                    std::slice::from_ref(&full_id),
                                                    cx,
                                                );
                                            }
                                        });
                                    }))
                                    .child(l(
                                        &format!("仅清附件 {}", fmt_bytes(slim_bytes)),
                                        &format!("Slim {}", fmt_bytes(slim_bytes)),
                                    ))
                                    .into_any_element()
                            })
                        } else {
                            None
                        };

                        let row_id = format!("sess-row-{}-{}", g.id, entry.id);
                        let row_hover = glass_row_hover_bg(cx);
                        let full_id_for_row = target_id.clone();
                        let slim_id_for_row = entry.slim_item.as_ref().map(|s| s.id.clone());

                        rows.push(
                            div()
                                .id(ElementId::Name(row_id.into()))
                                .group("session-row")
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(12.))
                                .px(px(14.))
                                .py(px(10.))
                                .when(!last, |d| {
                                    d.border_b_1().border_color(glass_hairline_color(cx))
                                })
                                .hover(move |d| d.bg(row_hover))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(10.))
                                        .child(if entry.is_active {
                                            div()
                                                .size(px(18.))
                                                .rounded(px(5.))
                                                .flex_shrink_0()
                                                .bg(rgb(0x0a84ff).opacity(if dark {
                                                    0.20
                                                } else {
                                                    0.12
                                                }))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .child(icon_px(
                                                    IconName::Lock,
                                                    px(11.),
                                                    rgb(0x0a84ff).into(),
                                                ))
                                                .into_any_element()
                                        } else if let Some(tid) = full_id_for_row {
                                            let slim_drop = slim_id_for_row.clone();
                                            Self::tri_checkbox(
                                                format!("chk-{tid}"),
                                                checked,
                                                false,
                                                agent_accent,
                                                cx,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.model.update(cx, |m, cx| {
                                                        if checked {
                                                            m.apply_agent_sessions_selection(
                                                                &[],
                                                                std::slice::from_ref(&tid),
                                                                cx,
                                                            );
                                                        } else {
                                                            let mut desel = Vec::new();
                                                            if !companion_tab
                                                                && let Some(sid) = &slim_drop
                                                            {
                                                                desel.push(sid.clone());
                                                            }
                                                            m.apply_agent_sessions_selection(
                                                                std::slice::from_ref(&tid),
                                                                &desel,
                                                                cx,
                                                            );
                                                        }
                                                    });
                                                }),
                                            )
                                        } else {
                                            div().size(px(18.)).flex_shrink_0().into_any_element()
                                        })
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
                                                        .gap(px(6.))
                                                        .min_w_0()
                                                        .child(
                                                            div()
                                                                .size(px(7.))
                                                                .rounded_full()
                                                                .flex_shrink_0()
                                                                .bg(agent_accent),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .text_size(px(13.))
                                                                .font_weight(FontWeight::MEDIUM)
                                                                .text_color(if entry.is_active {
                                                                    cx.theme()
                                                                        .foreground
                                                                        .opacity(0.75)
                                                                } else {
                                                                    cx.theme().foreground
                                                                })
                                                                .truncate()
                                                                .child(entry.title.clone()),
                                                        )
                                                        .when(
                                                            self.tab == ViewTab::ByProject
                                                                || self.tab == ViewTab::Orphans,
                                                            |d| {
                                                                d.child(Self::tag_pill(
                                                                    entry.agent.title().to_string(),
                                                                    agent_accent,
                                                                    dark,
                                                                ))
                                                            },
                                                        )
                                                        .when(entry.is_active, |d| {
                                                            d.child(Self::tag_pill(
                                                                l("活跃受保护", "Active"),
                                                                rgb(0x0a84ff),
                                                                dark,
                                                            ))
                                                        })
                                                        .when(entry.is_orphan(), |d| {
                                                            d.child(Self::tag_pill(
                                                                l("项目已删", "Orphan"),
                                                                rgb(0xf59e0b),
                                                                dark,
                                                            ))
                                                        })
                                                        .when(
                                                            entry.entry_kind
                                                                == SessionEntryKind::Companion,
                                                            |d| {
                                                                d.child(Self::tag_pill(
                                                                    l("附属缓存", "Companion"),
                                                                    rgb(0x06b6d4),
                                                                    dark,
                                                                ))
                                                            },
                                                        )
                                                        .when(
                                                            entry.is_oversized()
                                                                && entry.entry_kind
                                                                    == SessionEntryKind::Session,
                                                            |d| {
                                                                d.child(Self::tag_pill(
                                                                    l("胖会话", "Large"),
                                                                    rgb(0xf43f5e),
                                                                    dark,
                                                                ))
                                                            },
                                                        ),
                                                )
                                                .child(
                                                    div()
                                                        .text_size(px(11.5))
                                                        .text_color(cx.theme().muted_foreground)
                                                        .truncate()
                                                        .child(meta_line),
                                                ),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .flex_shrink_0()
                                        .when_some(slim_pill, |d, pill| d.child(pill))
                                        .when_some(reveal_path, |d, p| {
                                            d.child(
                                                div()
                                                    .id(ElementId::Name(
                                                        format!("rev-{}", entry.id).into(),
                                                    ))
                                                    .p(px(5.))
                                                    .rounded(px(6.))
                                                    .cursor_pointer()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .hover(|d| {
                                                        d.bg(if dark {
                                                            white().opacity(0.10)
                                                        } else {
                                                            black().opacity(0.06)
                                                        })
                                                        .text_color(cx.theme().foreground)
                                                    })
                                                    .on_click(move |_, _, cx| {
                                                        cx.stop_propagation();
                                                        crate::platform::reveal_in_finder(&p);
                                                    })
                                                    .child(icon_px(
                                                        IconName::FolderOpen,
                                                        px(13.),
                                                        cx.theme().muted_foreground,
                                                    )),
                                            )
                                        })
                                        .child(
                                            tabular_div()
                                                .min_w(px(68.))
                                                .text_right()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(cx.theme().foreground)
                                                .child(fmt_bytes(row_bytes)),
                                        ),
                                )
                                .into_any_element(),
                        );
                    }
                }

                let group_icon = if g.is_orphan_group {
                    IconName::FolderX
                } else if self.tab == ViewTab::ByProject {
                    IconName::Folder
                } else {
                    IconName::Bot
                };

                group_cards.push(
                    card_surface(cx)
                        .rounded(px(RADIUS_CARD))
                        .p(px(10.))
                        .flex()
                        .flex_col()
                        .gap(px(8.))
                        .child(
                            div()
                                .id(ElementId::Name(format!("grp-hdr-{}", g.id).into()))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .px(px(6.))
                                .py(px(4.))
                                .rounded(px(RADIUS_TILE))
                                .cursor_pointer()
                                .hover(|d| d.bg(glass_row_hover_bg(cx)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_group(&gid_toggle, cx);
                                }))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .flex()
                                        .items_center()
                                        .gap(px(10.))
                                        .child(icon_px(
                                            if expanded {
                                                IconName::ChevronDown
                                            } else {
                                                IconName::ChevronRight
                                            },
                                            px(14.),
                                            cx.theme().muted_foreground,
                                        ))
                                        .when(!g_selectable_ids.is_empty(), |d| {
                                            d.child(Self::tri_checkbox(
                                                format!("grp-chk-{}", g.id),
                                                g_all,
                                                g_some,
                                                accent,
                                                cx,
                                                cx.listener(move |this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.model.update(cx, |m, cx| {
                                                        if g_all {
                                                            m.apply_agent_sessions_selection(
                                                                &[],
                                                                &g_ids_click,
                                                                cx,
                                                            );
                                                        } else {
                                                            m.apply_agent_sessions_selection(
                                                                &g_ids_click,
                                                                &[],
                                                                cx,
                                                            );
                                                        }
                                                    });
                                                }),
                                            ))
                                        })
                                        .child(module_icon_well(group_icon, accent, cx))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .flex_col()
                                                .gap(px(1.))
                                                .child(
                                                    div()
                                                        .flex()
                                                        .items_center()
                                                        .gap(px(6.))
                                                        .min_w_0()
                                                        .child(
                                                            div()
                                                                .text_size(px(13.5))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(cx.theme().foreground)
                                                                .truncate()
                                                                .child(g.title.clone()),
                                                        )
                                                        .when(g.is_orphan_group, |d| {
                                                            d.child(Self::tag_pill(
                                                                l("项目已删除", "Deleted Project"),
                                                                rgb(0xf59e0b),
                                                                dark,
                                                            ))
                                                        }),
                                                )
                                                .when_some(g.subtitle.clone(), |d, sub| {
                                                    d.child(
                                                        div()
                                                            .text_size(px(11.5))
                                                            .text_color(cx.theme().muted_foreground)
                                                            .truncate()
                                                            .child(sub),
                                                    )
                                                }),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .flex_shrink_0()
                                        .child(meta_pill(
                                            l(
                                                &format!("{} 项", g.entries.len()),
                                                &format!("{} items", g.entries.len()),
                                            ),
                                            cx,
                                        ))
                                        .child(
                                            tabular_div()
                                                .min_w(px(68.))
                                                .text_right()
                                                .text_size(px(13.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(cx.theme().foreground)
                                                .child(fmt_bytes(g_bytes)),
                                        ),
                                ),
                        )
                        .when(expanded && !rows.is_empty(), |d| {
                            d.child(
                                recessed_well(cx)
                                    .overflow_hidden()
                                    .flex()
                                    .flex_col()
                                    .children(rows),
                            )
                        })
                        .into_any_element(),
                );
            }

            let empty_state = group_cards.is_empty().then(|| {
                card_surface(cx)
                    .rounded(px(RADIUS_CARD))
                    .p(px(28.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.))
                    .child(icon_px(
                        IconName::Bot,
                        px(24.),
                        cx.theme().muted_foreground.opacity(0.65),
                    ))
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(cx.theme().foreground)
                            .child(if !self.query.trim().is_empty() {
                                l("没有匹配的 AI 会话", "No matching AI sessions")
                            } else if self.tab == ViewTab::Orphans {
                                l("没有孤儿会话，所有关联项目都在", "No orphan sessions found")
                            } else {
                                l("当前视角下没有可清理项", "Nothing to clean in this view")
                            }),
                    )
            });

            div()
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .id("agent-sessions-scroll")
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(16.))
                        .max_w(px(1080.))
                        .px(px(28.))
                        .py(px(22.))
                        // 1. Glass-in-Glass Summary Header Card
                        .child(
                            card_surface(cx)
                                .rounded(px(RADIUS_CARD))
                                .p(px(16.))
                                .flex()
                                .flex_col()
                                .gap(px(14.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .justify_between()
                                        .gap(px(12.))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .flex()
                                                .items_center()
                                                .gap(px(12.))
                                                .child(
                                                    div()
                                                        .size(px(34.))
                                                        .rounded(px(RADIUS_WELL))
                                                        .flex_shrink_0()
                                                        .bg(rgb(0x8b5cf6).opacity(if dark {
                                                            0.20
                                                        } else {
                                                            0.13
                                                        }))
                                                        .border_1()
                                                        .border_color(rgb(0x8b5cf6).opacity(0.30))
                                                        .flex()
                                                        .items_center()
                                                        .justify_center()
                                                        .child(icon_px(
                                                            IconName::Bot,
                                                            px(18.),
                                                            rgb(0x8b5cf6).into(),
                                                        )),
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
                                                                .text_size(px(16.))
                                                                .font_weight(FontWeight::SEMIBOLD)
                                                                .text_color(cx.theme().foreground)
                                                                .child(l(
                                                                    "AI Agent 会话归纳与清理",
                                                                    "AI Agent Sessions",
                                                                )),
                                                        )
                                                        .child(
                                                            div()
                                                                .text_xs()
                                                                .text_color(
                                                                    cx.theme().muted_foreground,
                                                                )
                                                                .truncate()
                                                                .child(l(
                                                                    "自动保护配置、凭证、Skills 与 30 分钟内活跃会话；清理项移入废纸篓可随时恢复",
                                                                    "Protects configs, tokens, skills & live sessions (<30m); cleaned items move to Trash",
                                                                )),
                                                        ),
                                                ),
                                        )
                                        .child(
                                            div().flex_shrink_0().child(
                                                Button::new("agent-rescan")
                                                    .outline()
                                                    .small()
                                                    .icon(IconName::RotateCw)
                                                    .label(l("重新扫描", "Rescan"))
                                                    .disabled(loading)
                                                    .on_click(cx.listener(|this, _, _, cx| {
                                                        this.model.update(cx, |m, cx| {
                                                            m.run_agent_sessions_scan(cx);
                                                        });
                                                    })),
                                            ),
                                        ),
                                )
                                .child(
                                    recessed_well(cx)
                                        .p(px(14.))
                                        .flex()
                                        .flex_col()
                                        .gap(px(12.))
                                        .child(
                                            div()
                                                .flex()
                                                .items_baseline()
                                                .justify_between()
                                                .gap(px(12.))
                                                .child(big_number_bytes(total_bytes, px(30.), cx))
                                                .child(meta_pill(
                                                    l(
                                                        &format!("共 {} 条记录", rep.entries.len()),
                                                        &format!("{} total entries", rep.entries.len()),
                                                    ),
                                                    cx,
                                                )),
                                        )
                                        .child(
                                            div()
                                                .flex()
                                                .flex_wrap()
                                                .gap(px(10.))
                                                .child(Self::kpi_tile(
                                                    IconName::MessageSquare,
                                                    rgb(0x8b5cf6),
                                                    l("会话总数", "Sessions"),
                                                    format!("{session_count}"),
                                                    l(
                                                        &format!("{} 项胖会话 (>20MB)", rep.oversized_count()),
                                                        &format!("{} large (>20MB)", rep.oversized_count()),
                                                    ),
                                                    cx,
                                                ))
                                                .child(Self::kpi_tile(
                                                    IconName::FolderX,
                                                    rgb(0xf59e0b),
                                                    l("孤儿会话", "Orphan Sessions"),
                                                    fmt_bytes(orphan_bytes),
                                                    l(
                                                        &format!("{orphan_count} 条项目已删"),
                                                        &format!("{orphan_count} missing project"),
                                                    ),
                                                    cx,
                                                ))
                                                .child(Self::kpi_tile(
                                                    IconName::Layers,
                                                    rgb(0x06b6d4),
                                                    l("附属瘦身", "Companion Bloat"),
                                                    fmt_bytes(companion_bytes),
                                                    l("快照、日志与上传附件", "Snapshots, logs & uploads"),
                                                    cx,
                                                ))
                                                .child(Self::kpi_tile(
                                                    IconName::Shield,
                                                    rgb(0x0a84ff),
                                                    l("活跃受保护", "Active Protected"),
                                                    format!("{active_count}"),
                                                    l("30 分钟内写入已锁定", "Modified <30m locked"),
                                                    cx,
                                                )),
                                        ),
                                ),
                        )
                        // 2. View Mode Tabs + Search Row
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(10.))
                                .child(tabs_bar)
                                .child(
                                    div()
                                        .w(px(230.))
                                        .child(Input::new(&self.input).small().cleanable(true)),
                                ),
                        )
                        // 3. Batch Selection & Sort Toolbar
                        .child(
                            div()
                                .px(px(10.))
                                .py(px(7.))
                                .rounded(px(RADIUS_WELL))
                                .bg(glass_batch_bar_bg(cx))
                                .border_1()
                                .border_color(glass_hairline_color(cx))
                                .flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .items_center()
                                        .gap(px(4.))
                                        .child(Self::toolbar_chip(
                                            "ag-sel-all",
                                            if all_visible_selected {
                                                l("取消全选", "Deselect Page")
                                            } else {
                                                l(
                                                    &format!("全选本页 ({})", visible_ids.len()),
                                                    &format!("Select Page ({})", visible_ids.len()),
                                                )
                                            },
                                            all_visible_selected,
                                            cx,
                                            cx.listener(move |this, _, _, cx| {
                                                let ids = visible_ids.clone();
                                                this.model.update(cx, |m, cx| {
                                                    if all_visible_selected {
                                                        m.apply_agent_sessions_selection(
                                                            &[],
                                                            &ids,
                                                            cx,
                                                        );
                                                    } else {
                                                        m.apply_agent_sessions_selection(
                                                            &ids,
                                                            &[],
                                                            cx,
                                                        );
                                                    }
                                                });
                                            }),
                                        ))
                                        .when(!orphan_ids.is_empty(), |d| {
                                            let ids = orphan_ids.clone();
                                            let active = !ids.is_empty()
                                                && ids.iter().all(|id| selection.contains(id));
                                            d.child(Self::toolbar_chip(
                                                "ag-sel-orphans",
                                                l(
                                                    &format!("选孤儿 ({})", ids.len()),
                                                    &format!("Orphans ({})", ids.len()),
                                                ),
                                                active,
                                                cx,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.model.update(cx, |m, cx| {
                                                        m.apply_agent_sessions_selection(
                                                            &ids,
                                                            &[],
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            ))
                                        })
                                        .when(!old_30d_ids.is_empty(), |d| {
                                            let ids = old_30d_ids.clone();
                                            let active = !ids.is_empty()
                                                && ids.iter().all(|id| selection.contains(id));
                                            d.child(Self::toolbar_chip(
                                                "ag-sel-30d",
                                                l(
                                                    &format!("30 天前 ({})", ids.len()),
                                                    &format!("30d+ ({})", ids.len()),
                                                ),
                                                active,
                                                cx,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.model.update(cx, |m, cx| {
                                                        m.apply_agent_sessions_selection(
                                                            &ids,
                                                            &[],
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            ))
                                        })
                                        .when(!companion_ids.is_empty(), |d| {
                                            let ids = companion_ids.clone();
                                            let active = !ids.is_empty()
                                                && ids.iter().all(|id| selection.contains(id));
                                            d.child(Self::toolbar_chip(
                                                "ag-sel-companion",
                                                l("选附属瘦身", "Select Companion"),
                                                active,
                                                cx,
                                                cx.listener(move |this, _, _, cx| {
                                                    this.model.update(cx, |m, cx| {
                                                        m.apply_agent_sessions_selection(
                                                            &ids,
                                                            &[],
                                                            cx,
                                                        );
                                                    });
                                                }),
                                            ))
                                        })
                                        .when(sel_count > 0, |d| {
                                            d.child(Self::toolbar_chip(
                                                "ag-sel-clear",
                                                l("清空勾选", "Clear"),
                                                false,
                                                cx,
                                                cx.listener(|this, _, _, cx| {
                                                    this.model.update(cx, |m, cx| {
                                                        m.agent_sessions_selection.clear();
                                                        cx.notify();
                                                    });
                                                }),
                                            ))
                                        }),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(4.))
                                        .child(Self::toolbar_chip(
                                            "ag-sort-size",
                                            l("按大小", "Size"),
                                            self.sort == SortMode::Size,
                                            cx,
                                            cx.listener(|this, _, _, cx| {
                                                this.sort = SortMode::Size;
                                                cx.notify();
                                            }),
                                        ))
                                        .child(Self::toolbar_chip(
                                            "ag-sort-recent",
                                            l("按时间", "Recent"),
                                            self.sort == SortMode::Recent,
                                            cx,
                                            cx.listener(|this, _, _, cx| {
                                                this.sort = SortMode::Recent;
                                                cx.notify();
                                            }),
                                        ))
                                        .child(
                                            div()
                                                .w(px(1.))
                                                .h(px(14.))
                                                .mx(px(2.))
                                                .bg(glass_hairline_color(cx)),
                                        )
                                        .child(Self::toolbar_chip(
                                            "ag-expand-toggle",
                                            if all_expanded {
                                                l("全部收起", "Collapse All")
                                            } else {
                                                l("全部展开", "Expand All")
                                            },
                                            false,
                                            cx,
                                            cx.listener(move |this, _, _, cx| {
                                                if all_expanded {
                                                    for id in &all_group_ids {
                                                        this.expanded_groups.remove(id);
                                                    }
                                                } else {
                                                    for id in &all_group_ids {
                                                        this.expanded_groups.insert(id.clone());
                                                    }
                                                }
                                                cx.notify();
                                            }),
                                        )),
                                ),
                        )
                        // 4. Groups or Empty State
                        .children(group_cards)
                        .when_some(empty_state, |d, e| d.child(e)),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(icon_px(IconName::Bot, px(28.), rgb(0x8b5cf6).into()))
                .child(
                    Button::new("agent-start-scan")
                        .primary()
                        .label(l("扫描 AI 会话", "Scan AI Sessions"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.model.update(cx, |m, cx| m.run_agent_sessions_scan(cx));
                        })),
                )
                .into_any_element()
        };

        // Pinned Liquid Glass bottom bar
        let bottom_bar = div()
            .flex_shrink_0()
            .px(px(24.))
            .py(px(12.))
            .bg(glass_bottom_bar_bg(cx))
            .border_t_1()
            .border_color(glass_border_color(cx))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(16.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .child(
                        tabular_div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(if sel_count == 0 {
                                l("未勾选任何会话", "No sessions selected")
                            } else {
                                l(
                                    &format!(
                                        "已勾选 {sel_count} 项 · 预计释放 {}",
                                        fmt_bytes(sel_bytes)
                                    ),
                                    &format!("{sel_count} selected · {}", fmt_bytes(sel_bytes)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .truncate()
                            .child(l(
                                "均移入废纸篓，不会直接永久删除",
                                "All items move to Trash for safe recovery",
                            )),
                    ),
            )
            .child(
                div().flex_shrink_0().child(
                    Button::new("agent-clean-selected")
                        .primary()
                        .rounded(px(999.))
                        .icon(IconName::Trash)
                        .label(l("清理已选", "Clean Selected"))
                        .disabled(sel_count == 0 || clean_busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.model.update(cx, |m, cx| {
                                m.confirm_agent_sessions_clean(cx);
                            });
                        })),
                ),
            );

        div()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(body)
            .child(bottom_bar)
    }
}
