//! The window's frame: unified macOS sidebar + toolbar shell, cached page views, floating status
//! pill, and modal overlays (Clean Up sheet, full-window Clean Run, Settings, Alerts, Force Quit).

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Disableable as _, Sizable as _, Size};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::{bytes as fmt_bytes, l};
use disk_core::model::ThingKind;

use crate::app_model::{Alert, AppModel, ForceQuitPrompt, Page, Section, kind_color};
use crate::preferences::Appearance;
use crate::updater::Updater;
use crate::views::agent_sessions::AgentSessionsView;
use crate::views::category::CategoryView;
use crate::views::clean_run::CleanRunView;
use crate::views::clean_sheet::clean_sheet;
use crate::views::components::{
    glass_border_color, glass_canvas_bg, glass_modal_surface, glass_sidebar_bg, glass_toolbar_bg,
    icon_px, section_icon, status_pill, tabular_div,
};
use crate::views::external_disk_view::ExternalDiskView;
use crate::views::overview::OverviewView;
use crate::views::settings::SettingsView;
use crate::views::startup::StartupView;
use crate::views::system_scan::SystemScanView;
use crate::views::timeline::TimelineView;
use crate::views::treemap::TreemapView;

pub struct RootView {
    pub model: Entity<AppModel>,
    pub updater: Entity<Updater>,
    #[allow(dead_code)]
    pub hidden: bool,
    sidebar_collapsed: bool,
    should_move_window: bool,
    last_reduced_transparency: Option<bool>,

    // Persistent child views so local UI state (scroll, search, expanded rows, treemap stack) survives re-renders.
    overview: Entity<OverviewView>,
    categories: HashMap<ThingKind, Entity<CategoryView>>,
    treemap: Option<Entity<TreemapView>>,
    timeline: Entity<TimelineView>,
    external_views: HashMap<String, Entity<ExternalDiskView>>,
    clean_run_view: Option<Entity<CleanRunView>>,
    settings_view: Option<Entity<SettingsView>>,
    startup_view: Option<Entity<StartupView>>,
    system_scan_view: Option<Entity<SystemScanView>>,
    agent_sessions_view: Option<Entity<AgentSessionsView>>,
}

struct SidebarRow {
    id: ElementId,
    page: Page,
    title: String,
    icon: IconName,
    color: Option<Rgba>,
    number: Option<String>,
    busy: bool,
}

impl RootView {
    pub fn new(
        model: Entity<AppModel>,
        updater: Entity<Updater>,
        hidden: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&model, |_, _, cx| cx.notify()).detach();
        cx.observe(&updater, |_, _, cx| cx.notify()).detach();
        let overview = cx.new(|cx| OverviewView::new(model.clone(), cx));
        let timeline = cx.new(|cx| TimelineView::new(model.clone(), cx));
        RootView {
            model,
            updater,
            hidden,
            sidebar_collapsed: false,
            should_move_window: false,
            last_reduced_transparency: None,
            overview,
            categories: HashMap::new(),
            treemap: None,
            timeline,
            external_views: HashMap::new(),
            clean_run_view: None,
            settings_view: None,
            startup_view: None,
            system_scan_view: None,
            agent_sessions_view: None,
        }
    }

    fn page(&mut self, page: &Page, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if *page == Page::Settings {
            let helper = self.model.read(cx).helper.clone();
            let view = self
                .settings_view
                .get_or_insert_with(|| {
                    let model = self.model.clone();
                    let updater = self.updater.clone();
                    let h = helper.unwrap_or_else(|| cx.new(|_| crate::helper::Helper::new(false)));
                    cx.new(|cx| SettingsView::new(model, updater, h, cx))
                })
                .clone();
            return view.into_any_element();
        }
        if *page == Page::StartupItems {
            let model = self.model.clone();
            let view = self
                .startup_view
                .get_or_insert_with(|| cx.new(|cx| StartupView::new(model, window, cx)))
                .clone();
            return view.into_any_element();
        }
        if *page == Page::SystemScan {
            let model = self.model.clone();
            let view = self
                .system_scan_view
                .get_or_insert_with(|| cx.new(|cx| SystemScanView::new(model, window, cx)))
                .clone();
            return view.into_any_element();
        }
        if *page == Page::AgentSessions {
            let model = self.model.clone();
            let view = self
                .agent_sessions_view
                .get_or_insert_with(|| cx.new(|cx| AgentSessionsView::new(model, window, cx)))
                .clone();
            return view.into_any_element();
        }
        if self.model.read(cx).report.is_none() {
            let model = self.model.clone();
            return div()
                .id("first-scan")
                .size_full()
                .child(crate::views::components::first_scan_view(
                    model.read(cx),
                    cx,
                ))
                .into_any_element();
        }
        match page {
            Page::Settings | Page::StartupItems | Page::SystemScan | Page::AgentSessions => {
                unreachable!("handled above")
            }
            Page::Section(Section::Overview) => self.overview.clone().into_any_element(),
            Page::Section(Section::Disk) => {
                let tm = self
                    .treemap
                    .get_or_insert_with(|| {
                        let model = self.model.clone();
                        cx.new(|cx| TreemapView::new(model, None, cx))
                    })
                    .clone();
                tm.into_any_element()
            }
            Page::Section(Section::Timeline) => self.timeline.clone().into_any_element(),
            Page::Section(s) => {
                let kind = s.kind().expect("reclaim sections name a kind");
                let model = self.model.clone();
                let view = self
                    .categories
                    .entry(kind)
                    .or_insert_with(|| cx.new(|cx| CategoryView::new(model, kind, window, cx)))
                    .clone();
                view.into_any_element()
            }
            Page::Disk(id) => {
                let hit = self
                    .model
                    .read(cx)
                    .externals
                    .iter()
                    .find(|d| d.read(cx).id == *id)
                    .cloned();
                match hit {
                    Some(disk) => {
                        let model = self.model.clone();
                        // Recreate if the disk was ejected and re-plugged (new ExternalDisk entity).
                        let needs_new = self
                            .external_views
                            .get(id)
                            .is_none_or(|v| v.read(cx).disk != disk);
                        if needs_new {
                            let view = cx.new(|cx| ExternalDiskView::new(model, disk, cx));
                            self.external_views.insert(id.clone(), view.clone());
                            view.into_any_element()
                        } else {
                            self.external_views[id].clone().into_any_element()
                        }
                    }
                    None => self.overview.clone().into_any_element(),
                }
            }
        }
    }

    fn current_title(&self, page: &Page, cx: &App) -> String {
        match page {
            Page::Section(s) => s.title(),
            Page::Disk(id) => self
                .model
                .read(cx)
                .externals
                .iter()
                .find(|d| d.read(cx).id == *id)
                .map(|d| d.read(cx).volume.name.clone())
                .unwrap_or_else(|| l("外接磁盘", "External Disk")),
            Page::SystemScan => l("系统扫描", "System Scan"),
            Page::AgentSessions => l("AI 会话", "AI Sessions"),
            Page::StartupItems => l("开机启动项", "Startup Items"),
            Page::Settings => l("设置", "Settings"),
        }
    }

    fn section_row(&self, s: Section, m: &AppModel) -> SidebarRow {
        SidebarRow {
            id: ElementId::Name(format!("section-{:?}", s).into()),
            page: Page::Section(s),
            title: s.title(),
            icon: section_icon(s),
            color: s.kind().map(kind_color),
            number: match s {
                Section::Browsers => {
                    let n = m.kind_count(ThingKind::Browser);
                    (n > 0).then(|| n.to_string())
                }
                _ => s
                    .kind()
                    .map(|k| {
                        if k == ThingKind::App {
                            m.occupied(k)
                        } else {
                            m.reclaimable(k)
                        }
                    })
                    .filter(|b| *b > 0)
                    .map(fmt_bytes),
            },
            busy: false,
        }
    }

    fn render_sidebar_row(
        &self,
        row: SidebarRow,
        active: &Page,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = *active == row.page;
        let icon_color: Hsla = if selected {
            cx.theme().primary_foreground
        } else if let Some(c) = row.color {
            c.into()
        } else {
            cx.theme().primary
        };
        let text_color = if selected {
            cx.theme().primary_foreground
        } else {
            cx.theme().foreground
        };
        let number_color = if selected {
            cx.theme().primary_foreground.opacity(0.85)
        } else {
            cx.theme().muted_foreground
        };
        let dark = cx.theme().mode.is_dark();
        let hover_bg = if selected {
            cx.theme().primary
        } else if dark {
            white().opacity(0.08)
        } else {
            white().opacity(0.55)
        };
        div()
            .id(row.id)
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .h(px(32.))
            .px(px(10.))
            .rounded(px(crate::views::components::RADIUS_TILE))
            .cursor_pointer()
            .when(selected, |d| {
                d.bg(cx.theme().primary)
                    .border_1()
                    .border_color(white().opacity(if dark { 0.22 } else { 0.28 }))
                    .shadow_xs()
            })
            .hover(move |d| d.bg(hover_bg))
            .on_click(cx.listener(move |this, _, _, cx| {
                let page = row.page.clone();
                this.model.update(cx, |m, cx| m.set_page(page, cx));
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .min_w_0()
                    .flex_1()
                    .child(icon_px(row.icon, px(15.), icon_color))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(if selected {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(text_color)
                            .truncate()
                            .child(row.title),
                    ),
            )
            .when(row.busy, |d| {
                d.child(Spinner::new().with_size(Size::XSmall).color(number_color))
            })
            .when(!row.busy && row.number.is_some(), |d| {
                d.child(
                    tabular_div()
                        .text_size(px(11.5))
                        .text_color(number_color)
                        .flex_shrink_0()
                        .child(row.number.unwrap_or_default()),
                )
            })
            .into_any_element()
    }

    fn sidebar_group_label(title: String, cx: &App) -> AnyElement {
        div()
            .px(px(10.))
            .pt(px(14.))
            .pb(px(4.))
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(cx.theme().muted_foreground.opacity(0.85))
            .child(title)
            .into_any_element()
    }

    fn render_sidebar(&self, active: &Page, cx: &mut Context<Self>) -> AnyElement {
        let m = self.model.read(cx);
        let overview_row = self.section_row(Section::Overview, m);
        let reclaim_rows: Vec<SidebarRow> = Section::RECLAIM
            .iter()
            .map(|&s| self.section_row(s, m))
            .collect();
        let browser_row = self.section_row(Section::Browsers, m);
        let explore_rows: Vec<SidebarRow> = Section::EXPLORE
            .iter()
            .map(|&s| self.section_row(s, m))
            .collect();
        let ext_rows: Vec<SidebarRow> = m
            .externals
            .iter()
            .map(|d| {
                let d = d.read(cx);
                let rec = d.reclaimable();
                SidebarRow {
                    id: ElementId::Name(format!("disk-{}", d.id).into()),
                    page: Page::Disk(d.id.clone()),
                    title: d.volume.name.clone(),
                    icon: IconName::HardDrive,
                    color: None,
                    number: (rec > 0).then(|| fmt_bytes(rec)),
                    busy: d.is_busy(),
                }
            })
            .collect();
        let has_externals = !ext_rows.is_empty();
        let has_update = self.updater.read(cx).release().is_some();

        let sys_rec = m.system_scan_reclaimable();
        let system_scan_row = SidebarRow {
            id: ElementId::Name("page-SystemScan".into()),
            page: Page::SystemScan,
            title: l("系统扫描", "System Scan"),
            icon: IconName::Sparkles,
            color: Some(rgb(0xf59e0b)),
            number: (sys_rec > 0).then(|| fmt_bytes(sys_rec)),
            busy: m.system_scan_loading,
        };
        let agent_rec = m.agent_sessions_reclaimable();
        let agent_sessions_row = SidebarRow {
            id: ElementId::Name("page-AgentSessions".into()),
            page: Page::AgentSessions,
            title: l("AI 会话", "AI Sessions"),
            icon: IconName::Bot,
            color: Some(rgb(0x8b5cf6)),
            number: (agent_rec > 0).then(|| fmt_bytes(agent_rec)),
            busy: m.agent_sessions_loading,
        };
        let startup_enabled = m.startup_enabled_count();
        let startup_row = SidebarRow {
            id: ElementId::Name("page-StartupItems".into()),
            page: Page::StartupItems,
            title: l("开机启动项", "Startup Items"),
            icon: IconName::Activity,
            color: Some(rgb(0x34c759)),
            number: (startup_enabled > 0).then(|| startup_enabled.to_string()),
            busy: m.startup_loading,
        };

        let mut items: Vec<AnyElement> = Vec::new();
        items.push(self.render_sidebar_row(overview_row, active, cx));
        items.push(Self::sidebar_group_label(l("可以清理", "Reclaim"), cx));
        for r in reclaim_rows {
            items.push(self.render_sidebar_row(r, active, cx));
        }
        items.push(Self::sidebar_group_label(l("系统工具", "System"), cx));
        items.push(self.render_sidebar_row(system_scan_row, active, cx));
        items.push(self.render_sidebar_row(agent_sessions_row, active, cx));
        items.push(self.render_sidebar_row(startup_row, active, cx));
        items.push(Self::sidebar_group_label(l("隐私", "Privacy"), cx));
        items.push(self.render_sidebar_row(browser_row, active, cx));
        items.push(Self::sidebar_group_label(l("透视", "Explore"), cx));
        for r in explore_rows {
            items.push(self.render_sidebar_row(r, active, cx));
        }
        if has_externals {
            items.push(Self::sidebar_group_label(
                l("外接磁盘", "External Disks"),
                cx,
            ));
            for r in ext_rows {
                items.push(self.render_sidebar_row(r, active, cx));
            }
        }

        let update_card =
            has_update.then(|| crate::views::update_views::update_card(&self.updater, cx));

        div()
            .w(px(232.))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(glass_sidebar_bg(cx))
            .border_r_1()
            .border_color(glass_border_color(cx))
            // Top bar reserving room for macOS traffic lights + sidebar toggle button.
            .child(
                div()
                    .id("sidebar-titlebar")
                    .h(px(46.))
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .px(px(10.))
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
                    }))
                    .child(
                        Button::new("collapse-sidebar")
                            .ghost()
                            .small()
                            .icon(IconName::PanelLeft)
                            .tooltip(l("收起侧边栏", "Hide Sidebar"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.sidebar_collapsed = true;
                                cx.notify();
                            })),
                    ),
            )
            // Scrollable navigation list.
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .overflow_y_scrollbar()
                    .id("sidebar-scroll")
                    .child(
                        div()
                            .px(px(10.))
                            .pb(px(12.))
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .children(items),
                    ),
            )
            // Bottom update card (when an update exists).
            .when_some(update_card, |d, card| {
                d.child(div().px(px(10.)).pb(px(10.)).child(card))
            })
            .into_any_element()
    }

    fn render_toolbar(&self, active: &Page, cx: &mut Context<Self>) -> AnyElement {
        let title = self.current_title(active, cx);
        let (busy, is_demo) = {
            let m = self.model.read(cx);
            let disk_busy = m.current_disk(cx).is_some_and(|d| d.read(cx).is_busy());
            (m.is_busy() || disk_busy, m.is_demo())
        };
        let is_dark = cx.theme().mode.is_dark();

        div()
            .id("content-titlebar")
            .h(px(46.))
            .w_full()
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .px(px(18.))
            .when(self.sidebar_collapsed, |d| d.pl(px(84.)))
            .border_b_1()
            .border_color(glass_border_color(cx))
            .bg(glass_toolbar_bg(cx))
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
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .when(self.sidebar_collapsed, |d| {
                        d.child(
                            Button::new("expand-sidebar")
                                .ghost()
                                .small()
                                .icon(IconName::PanelLeft)
                                .tooltip(l("显示侧边栏", "Show Sidebar"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.sidebar_collapsed = false;
                                    cx.notify();
                                })),
                        )
                    })
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(cx.theme().foreground)
                            .child(title),
                    )
                    .when(is_demo, |d| {
                        d.child(
                            div()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .px(px(7.))
                                .py(px(2.))
                                .rounded_full()
                                .bg(cx.theme().primary.opacity(0.12))
                                .text_color(cx.theme().primary)
                                .child("DEMO"),
                        )
                    }),
            )
            .child({
                let pill_bg = if is_dark {
                    white().opacity(0.07)
                } else {
                    white().opacity(0.56)
                };
                let pill_border = if is_dark {
                    white().opacity(0.13)
                } else {
                    black().opacity(0.07)
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .px(px(4.))
                            .py(px(3.))
                            .rounded_full()
                            .bg(pill_bg)
                            .border_1()
                            .border_color(pill_border)
                            .shadow_xs()
                            .child(
                                Button::new("toolbar-rescan")
                                    .ghost()
                                    .small()
                                    .rounded(px(999.))
                                    .icon(IconName::RotateCw)
                                    .disabled(busy || is_demo)
                                    .tooltip(l("重新扫描 (⌘R)", "Rescan (⌘R)"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.model.update(cx, |m, cx| m.rescan_current(cx));
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .px(px(4.))
                            .py(px(3.))
                            .rounded_full()
                            .bg(pill_bg)
                            .border_1()
                            .border_color(pill_border)
                            .shadow_xs()
                            .child(
                                Button::new("toggle-theme")
                                    .ghost()
                                    .small()
                                    .rounded(px(999.))
                                    .icon(if is_dark {
                                        IconName::Sun
                                    } else {
                                        IconName::Moon
                                    })
                                    .tooltip(if is_dark {
                                        l("切换到浅色外观", "Switch to Light Mode")
                                    } else {
                                        l("切换到深色外观", "Switch to Dark Mode")
                                    })
                                    .on_click(move |_, _, cx| {
                                        let next = if is_dark {
                                            Appearance::Light
                                        } else {
                                            Appearance::Dark
                                        };
                                        next.save();
                                        Appearance::apply(next, cx);
                                    }),
                            )
                            .child(
                                Button::new("toolbar-settings")
                                    .when(*active == Page::Settings, |b| b.primary())
                                    .when(*active != Page::Settings, |b| b.ghost())
                                    .small()
                                    .rounded(px(999.))
                                    .icon(IconName::Settings)
                                    .tooltip(l("设置 (⌘,)", "Settings (⌘,)"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.model.update(cx, |m, cx| m.toggle_settings(cx));
                                    })),
                            ),
                    )
            })
            .into_any_element()
    }

    fn render_alert_modal(&self, alert: Alert, cx: &mut Context<Self>) -> AnyElement {
        let model = self.model.clone();
        let buttons: Vec<AnyElement> = alert
            .buttons
            .iter()
            .enumerate()
            .map(|(idx, btn)| {
                let model = model.clone();
                let is_primary = idx == 0;
                let b = Button::new(ElementId::Name(format!("alert-btn-{idx}").into()))
                    .label(btn.title.clone())
                    .when(is_primary, |b| b.primary())
                    .when(!is_primary, |b| b.outline())
                    .on_click(move |_, _, cx| {
                        model.update(cx, |m, cx| m.answer_alert(idx, cx));
                    });
                b.into_any_element()
            })
            .collect();

        let scrim = if cx.theme().mode.is_dark() {
            black().opacity(0.48)
        } else {
            black().opacity(0.28)
        };
        div()
            .id("alert-backdrop")
            .size_full()
            .absolute()
            .inset_0()
            .bg(scrim)
            .flex()
            .items_center()
            .justify_center()
            .child(
                glass_modal_surface(cx)
                    .w(px(420.))
                    .p_6()
                    .rounded(px(crate::views::components::RADIUS_MODAL))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .size(px(34.))
                                    .rounded_full()
                                    .bg(cx.theme().primary.opacity(0.12))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon_px(IconName::Info, px(18.), cx.theme().primary)),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(alert.title),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(alert.text),
                    )
                    .child(div().flex().justify_end().gap_2().children(buttons)),
            )
            .into_any_element()
    }

    fn render_force_quit_modal(
        &self,
        prompt: ForceQuitPrompt,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let model_skip = self.model.clone();
        let model_quit = self.model.clone();
        let scrim = if cx.theme().mode.is_dark() {
            black().opacity(0.50)
        } else {
            black().opacity(0.30)
        };
        div()
            .id("force-quit-backdrop")
            .size_full()
            .absolute()
            .inset_0()
            .bg(scrim)
            .flex()
            .items_center()
            .justify_center()
            .child(
                glass_modal_surface(cx)
                    .w(px(440.))
                    .p_6()
                    .rounded(px(crate::views::components::RADIUS_MODAL))
                    .flex()
                    .flex_col()
                    .gap_4()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(
                                div()
                                    .size(px(36.))
                                    .rounded_full()
                                    .bg(rgb(0xff9f0a).opacity(0.15))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(icon_px(
                                        IconName::TriangleAlert,
                                        px(18.),
                                        rgb(0xff9f0a).into(),
                                    )),
                            )
                            .child(
                                div()
                                    .text_base()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(cx.theme().foreground)
                                    .child(l(
                                        &format!("「{}」正在被程序使用", prompt.item_label),
                                        &format!("“{}” is in use", prompt.item_label),
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(l(
                                &format!(
                                    "进程 {} (PID {}) 正在占用这一项。要强行退出它后继续清理，还是跳过这一项？",
                                    prompt.executable, prompt.pid
                                ),
                                &format!(
                                    "Process {} (PID {}) is using this item. Force quit it to continue, or skip this item?",
                                    prompt.executable, prompt.pid
                                ),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("fq-skip")
                                    .outline()
                                    .label(l("跳过", "Skip"))
                                    .on_click(move |_, _, cx| {
                                        model_skip.update(cx, |m, cx| m.answer_force_quit(false, cx));
                                    }),
                            )
                            .child(
                                Button::new("fq-yes")
                                    .danger()
                                    .label(l("强行退出并清理", "Force Quit & Clean"))
                                    .on_click(move |_, _, cx| {
                                        model_quit.update(cx, |m, cx| m.answer_force_quit(true, cx));
                                    }),
                            ),
                    ),
            )
            .into_any_element()
    }
}

impl Render for RootView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (page, running, confirming, alert, force_quit) = {
            let m = self.model.read(cx);
            (
                m.page.clone(),
                m.clean_run.is_some(),
                m.confirming,
                m.alert.clone(),
                m.force_quit.clone(),
            )
        };

        // Drop cached views for ejected external disks so their ScanTrees/Reports are freed.
        if !self.external_views.is_empty() {
            let live_externals = self.model.read(cx).externals.clone();
            self.external_views.retain(|id, view| {
                let v_disk = &view.read(cx).disk;
                live_externals
                    .iter()
                    .any(|d| d == v_disk && d.read(cx).id == *id)
            });
        }

        // Keep CleanRunView cached while running, drop it when finished.
        if running {
            if self.clean_run_view.is_none() {
                let model = self.model.clone();
                self.clean_run_view = Some(cx.new(|cx| CleanRunView::new(model, cx)));
            }
        } else {
            self.clean_run_view = None;
        }

        let body = self.page(&page, window, cx);
        let pill = {
            let m = self.model.read(cx);
            if m.report.is_some() {
                status_pill(m, cx)
            } else {
                None
            }
        };

        let sidebar = (!self.sidebar_collapsed).then(|| self.render_sidebar(&page, cx));
        let toolbar = self.render_toolbar(&page, cx);
        let dark = cx.theme().mode.is_dark();
        let solid_window = crate::platform::reduce_transparency()
            || crate::preferences::WindowOpacity::current_pct()
                >= crate::preferences::WindowOpacity::MAX_PCT;
        if self.last_reduced_transparency != Some(solid_window) {
            self.last_reduced_transparency = Some(solid_window);
            window.set_background_appearance(if solid_window {
                WindowBackgroundAppearance::Opaque
            } else {
                WindowBackgroundAppearance::Blurred
            });
        }
        let modal_scrim = if dark {
            black().opacity(0.48)
        } else {
            black().opacity(0.26)
        };
        let clean_run_bg = if dark {
            if solid_window {
                rgb(0x13151b).into()
            } else {
                Hsla::from(rgb(0x0c0e14).opacity(0.91))
            }
        } else if solid_window {
            rgb(0xfafbfd).into()
        } else {
            Hsla::from(rgb(0xfafbfd).opacity(0.91))
        };

        div()
            .size_full()
            .relative()
            .flex()
            .bg(transparent_black())
            .text_color(cx.theme().foreground)
            .key_context("Root")
            .when_some(sidebar, |d, s| d.child(s))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .relative()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .bg(glass_canvas_bg(cx))
                    .child(toolbar)
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .relative()
                            .overflow_hidden()
                            .child(body)
                            .when_some(pill, |d, p| {
                                d.child(
                                    div()
                                        .absolute()
                                        .bottom(px(16.))
                                        .left_0()
                                        .right_0()
                                        .flex()
                                        .justify_center()
                                        .child(p),
                                )
                            }),
                    ),
            )
            // Full-window Clean Run overlay (matches macOS native full-window cleanup presentation).
            .when_some(self.clean_run_view.clone(), |d, view| {
                d.child(
                    div()
                        .size_full()
                        .absolute()
                        .inset_0()
                        .bg(clean_run_bg)
                        .child(view),
                )
            })
            // Clean Up confirmation sheet modal.
            .when(confirming && !running, |d| {
                let model_bg = self.model.clone();
                d.child(
                    div()
                        .id("clean-sheet-backdrop")
                        .size_full()
                        .absolute()
                        .inset_0()
                        .bg(modal_scrim)
                        .flex()
                        .items_center()
                        .justify_center()
                        .p_6()
                        .on_click(move |_, _, cx| {
                            model_bg.update(cx, |m, cx| m.close_confirm(cx));
                        })
                        .child(
                            div()
                                .id("clean-sheet-stop")
                                .on_click(|_, _, cx| cx.stop_propagation())
                                .child(clean_sheet(&self.model, cx)),
                        ),
                )
            })
            // Alert dialog (above everything else).
            .when_some(alert, |d, a| d.child(self.render_alert_modal(a, cx)))
            // Force-quit prompt (during Clean Run).
            .when_some(force_quit, |d, fq| {
                d.child(self.render_force_quit_modal(fq, cx))
            })
    }
}
