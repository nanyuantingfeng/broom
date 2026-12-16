//! Settings page: rendered directly in the main Body area with macOS Sequoia/Tahoe
//! inset-grouped Liquid Glass cards, colorful squircle row icons, native elevated segmented
//! controls, and clean typography matching Overview and Category pages.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::theme::ActiveTheme;
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use disk_core::fmt::l;

use crate::app_model::AppModel;
use crate::command_line_tool::CommandLineTool;
use crate::helper::Helper;
use crate::preferences::{Appearance, DockIcon, Language, WindowOpacity};
use crate::updater::Updater;
use crate::views::components::{
    card_surface, icon_px, meta_pill, recessed_well, segmented_item, segmented_track, tabular_div,
};

pub struct SettingsView {
    pub model: Entity<AppModel>,
    pub updater: Entity<Updater>,
    pub helper: Entity<Helper>,
    cli: Option<Entity<CommandLineTool>>,
    appearance: Appearance,
    opacity_pct: u8,
    opacity_slider: Entity<SliderState>,
    language: Language,
    hide_dock_icon: bool,
}

impl SettingsView {
    pub fn new(
        model: Entity<AppModel>,
        updater: Entity<Updater>,
        helper: Entity<Helper>,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&updater, |_, _, cx| cx.notify()).detach();
        cx.observe(&helper, |_, _, cx| cx.notify()).detach();
        let cli_probe = CommandLineTool::new();
        let cli = if cli_probe.bundled.is_some() {
            let e = cx.new(|_| cli_probe);
            cx.observe(&e, |_, _, cx| cx.notify()).detach();
            Some(e)
        } else {
            None
        };
        let opacity_pct = WindowOpacity::current_pct();
        let opacity_slider = cx.new(|_| {
            SliderState::new()
                .min(f32::from(WindowOpacity::MIN_PCT))
                .max(f32::from(WindowOpacity::MAX_PCT))
                .step(1.0)
                .default_value(f32::from(opacity_pct))
        });
        cx.subscribe(&opacity_slider, |this, _, ev: &SliderEvent, cx| match ev {
            SliderEvent::Change(val) => {
                let pct = WindowOpacity::clamp_pct(val.end().round() as u8);
                if pct == this.opacity_pct {
                    return;
                }
                this.opacity_pct = pct;
                // `set_live` refreshes window paint directly without notifying AppModel observers.
                WindowOpacity::set_live(pct, cx);
                cx.notify();
            }
            SliderEvent::Release(val) => {
                let pct = WindowOpacity::clamp_pct(val.end().round() as u8);
                this.opacity_pct = pct;
                WindowOpacity::save(pct);
                WindowOpacity::set_live(pct, cx);
                cx.notify();
            }
        })
        .detach();
        SettingsView {
            model,
            updater,
            helper,
            cli,
            appearance: Appearance::saved(),
            opacity_pct,
            opacity_slider,
            language: Language::saved(),
            hide_dock_icon: DockIcon::enabled(),
        }
    }

    /// 28×28 macOS System Settings squircle icon badge.
    fn row_badge(icon: IconName, tint: Rgba, muted: bool) -> AnyElement {
        let bg = if muted {
            tint.opacity(0.45)
        } else {
            tint.opacity(1.0)
        };
        div()
            .size(px(28.))
            .rounded(px(crate::views::components::RADIUS_TILE))
            .bg(bg)
            .border_1()
            .border_color(white().opacity(0.22))
            .flex()
            .items_center()
            .justify_center()
            .flex_shrink_0()
            .child(icon_px(icon, px(15.), white()))
            .into_any_element()
    }

    /// Elevated macOS inset-grouped row with leading icon badge, label/subtitle, trailing control,
    /// and a clean indented hairline separator.
    #[allow(clippy::too_many_arguments)]
    fn setting_row(
        icon: IconName,
        tint: Rgba,
        title: String,
        subtitle: Option<String>,
        control: AnyElement,
        disabled_look: bool,
        last: bool,
        cx: &App,
    ) -> AnyElement {
        let dark = cx.theme().mode.is_dark();
        let sep_color = if dark {
            white().opacity(0.08)
        } else {
            black().opacity(0.06)
        };
        let title_color = if disabled_look {
            cx.theme().foreground.opacity(0.52)
        } else {
            cx.theme().foreground
        };

        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .px(px(16.))
                    .py(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(12.))
                            .child(Self::row_badge(icon, tint, disabled_look))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(13.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(title_color)
                                            .child(title),
                                    )
                                    .when_some(subtitle, |d, sub| {
                                        d.child(
                                            div()
                                                .text_size(px(12.))
                                                .line_height(px(16.))
                                                .text_color(cx.theme().muted_foreground)
                                                .child(sub),
                                        )
                                    }),
                            ),
                    )
                    .child(div().flex_shrink_0().child(control)),
            )
            .when(!last, |d| {
                d.child(div().h(px(1.)).ml(px(56.)).mr(px(16.)).bg(sep_color))
            })
            .into_any_element()
    }

    /// macOS inset-grouped Liquid Glass section card.
    fn group(title: String, rows: Vec<AnyElement>, footer: Option<String>, cx: &App) -> AnyElement {
        card_surface(cx)
            .rounded(px(crate::views::components::RADIUS_CARD))
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .px(px(6.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(cx.theme().muted_foreground)
                    .child(title),
            )
            .child(
                recessed_well(cx)
                    .overflow_hidden()
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .when_some(footer, |d, f| {
                d.child(
                    div()
                        .px(px(6.))
                        .pt(px(2.))
                        .text_size(px(11.5))
                        .line_height(px(16.5))
                        .text_color(cx.theme().muted_foreground.opacity(0.9))
                        .child(f),
                )
            })
            .into_any_element()
    }

    /// Native macOS segmented control: recessed pill track with an elevated floating thumb.
    fn segmented_track(items: Vec<AnyElement>, cx: &App) -> AnyElement {
        segmented_track(items, cx)
    }

    fn segmented_item(
        id: String,
        label: String,
        picked: bool,
        cx: &App,
        on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> AnyElement {
        segmented_item(id, label, picked, cx, on_click)
    }
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = cx.theme().mode.is_dark();
        let (enabled, current, last_checked, checking, checks_auto, installs_auto) = {
            let u = self.updater.read(cx);
            (
                u.enabled,
                u.current.to_string(),
                u.last_check
                    .map(|d| disk_core::fmt::ago(Some(d), disk_core::fmt::now()))
                    .unwrap_or_else(|| l("从未", "Never")),
                u.checking,
                u.checks_automatically,
                u.installs_automatically,
            )
        };
        let (helper_available, helper_on, needs_approval, helper_problem) = {
            let h = self.helper.read(cx);
            (
                h.available,
                h.state != crate::helper::State::Off,
                h.state == crate::helper::State::NeedsApproval,
                h.problem.clone(),
            )
        };

        let updater = self.updater.clone();
        let helper = self.helper.clone();
        let mut sections: Vec<AnyElement> = Vec::new();

        // 1. General
        let appearance = self.appearance;
        let language = self.language;
        let hide_dock = self.hide_dock_icon;

        let appearance_items: Vec<AnyElement> = Appearance::ALL
            .iter()
            .map(|&a| {
                let picked = a == appearance;
                Self::segmented_item(
                    format!("app-{a:?}"),
                    a.title(),
                    picked,
                    cx,
                    cx.listener(move |this, _, _, cx| {
                        this.appearance = a;
                        a.save();
                        Appearance::apply(a, cx);
                        cx.notify();
                    }),
                )
            })
            .collect();
        let appearance_picker = Self::segmented_track(appearance_items, cx);

        let language_items: Vec<AnyElement> = Language::ALL
            .iter()
            .map(|&g| {
                let picked = g == language;
                Self::segmented_item(
                    format!("lang-{g:?}"),
                    g.title(),
                    picked,
                    cx,
                    cx.listener(move |this, _, _, cx| {
                        this.language = g;
                        g.save();
                        Language::apply(g, cx);
                        this.model.update(cx, |m, cx| m.on_language_changed(cx));
                        cx.notify();
                    }),
                )
            })
            .collect();
        let language_picker = Self::segmented_track(language_items, cx);

        let dock_switch = Switch::new("dock-switch")
            .checked(hide_dock)
            .on_click(cx.listener(|this, on, _, cx| {
                this.hide_dock_icon = *on;
                DockIcon::set_enabled(*on);
                cx.notify();
            }))
            .into_any_element();

        let reduced = crate::platform::reduce_transparency();
        let opacity_pct = self.opacity_pct;
        let opacity_control = div()
            .flex()
            .items_center()
            .gap(px(10.))
            .when(!reduced && opacity_pct != WindowOpacity::DEFAULT_PCT, |d| {
                d.child(
                    div()
                        .id("opacity-reset")
                        .text_xs()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(cx.theme().primary)
                        .cursor_pointer()
                        .hover(|d| d.opacity(0.8))
                        .child(l("重置", "Reset"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            let default_pct = WindowOpacity::DEFAULT_PCT;
                            this.opacity_pct = default_pct;
                            WindowOpacity::save(default_pct);
                            WindowOpacity::set_live(default_pct, cx);
                            this.opacity_slider.update(cx, |s, cx| {
                                s.set_value(f32::from(default_pct), window, cx);
                            });
                            this.model.update(cx, |_, cx| cx.notify());
                            cx.notify();
                        })),
                )
            })
            .child(
                div().w(px(180.)).child(
                    Slider::new(&self.opacity_slider)
                        .horizontal()
                        .bg(cx.theme().primary)
                        .text_color(white())
                        .disabled(reduced),
                ),
            )
            .child(
                tabular_div()
                    .w(px(46.))
                    .py(px(3.))
                    .rounded(px(7.))
                    .text_center()
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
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
                    .text_color(if reduced {
                        cx.theme().muted_foreground
                    } else {
                        cx.theme().foreground.opacity(0.88)
                    })
                    .child(if reduced {
                        "100%".to_string()
                    } else {
                        format!("{opacity_pct}%")
                    }),
            )
            .into_any_element();

        sections.push(Self::group(
            l("通用", "General"),
            vec![
                Self::setting_row(
                    if dark { IconName::Moon } else { IconName::Sun },
                    rgb(0x5856d6),
                    l("外观", "Appearance"),
                    Some(l(
                        "跟随系统或手动切换浅色与深色模式",
                        "Match macOS or choose Light / Dark",
                    )),
                    appearance_picker,
                    false,
                    false,
                    cx,
                ),
                Self::setting_row(
                    IconName::Layers,
                    rgb(0x0ea5e9),
                    l("窗口不透明度", "Window Opacity"),
                    Some(if reduced {
                        l(
                            "系统已开启「减少透明度」，当前使用纯色背景",
                            "macOS Reduce Transparency is on; using solid backgrounds",
                        )
                    } else {
                        l(
                            "拖动实时调节毛玻璃透光程度（值越低越透明）",
                            "Drag to tune frosted glass live (lower is more transparent)",
                        )
                    }),
                    opacity_control,
                    reduced,
                    false,
                    cx,
                ),
                Self::setting_row(
                    IconName::Globe,
                    rgb(0x007aff),
                    l("语言", "Language"),
                    Some(l(
                        "界面显示语言，切换后立即生效",
                        "Display language, updates immediately",
                    )),
                    language_picker,
                    false,
                    false,
                    cx,
                ),
                Self::setting_row(
                    IconName::AppWindowMac,
                    rgb(0x34c759),
                    l(
                        "最小化到菜单栏后隐藏 Dock 图标",
                        "Hide Dock icon when minimized to menu bar",
                    ),
                    Some(l(
                        "窗口全部关闭或最小化后仅保留菜单栏图标",
                        "Keep only the menu bar item when no windows are open",
                    )),
                    dock_switch,
                    false,
                    true,
                    cx,
                ),
            ],
            None,
            cx,
        ));

        // 2. Command Line Tool (`broom`), when bundled
        if let Some(cli) = &self.cli {
            let (installed_path, can_install, working, problem) = {
                let c = cli.read(cx);
                (
                    c.installed().map(|cp| cp.path.clone()),
                    c.can_install(),
                    c.is_working,
                    c.problem.clone(),
                )
            };

            let cli_btn = if installed_path.is_some() {
                let cli_rm = cli.clone();
                Button::new("cli-remove")
                    .outline()
                    .small()
                    .label(l("移除链接", "Remove Link"))
                    .disabled(working)
                    .on_click(move |_, _, cx| cli_rm.update(cx, |c, cx| c.remove(cx)))
                    .into_any_element()
            } else {
                let cli_in = cli.clone();
                Button::new("cli-install")
                    .primary()
                    .small()
                    .label(l("安装 broom", "Install broom"))
                    .disabled(working || !can_install)
                    .on_click(move |_, _, cx| cli_in.update(cx, |c, cx| c.install(cx)))
                    .into_any_element()
            };

            let mut cli_rows = vec![Self::setting_row(
                IconName::Hammer,
                if dark { rgb(0x525866) } else { rgb(0x3a3f4b) },
                l("broom 命令行工具", "broom Command Line Tool"),
                Some(installed_path.unwrap_or_else(|| {
                    l(
                        "链接到 /usr/local/bin/broom 供终端使用",
                        "Link to /usr/local/bin/broom for terminal use",
                    )
                })),
                cli_btn,
                false,
                problem.is_none(),
                cx,
            )];
            if let Some(err) = problem {
                cli_rows.push(
                    div()
                        .px(px(16.))
                        .py(px(10.))
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(err)
                        .into_any_element(),
                );
            }
            sections.push(Self::group(l("命令行", "Command Line"), cli_rows, None, cx));
        }

        // 3. Uninstalling helper
        let helper_switch = Switch::new("helper-switch")
            .checked(helper_on)
            .disabled(!helper_available)
            .on_click({
                let helper = helper.clone();
                move |on, _, cx| {
                    if *on {
                        helper.update(cx, |h, cx| h.turn_on(cx));
                    } else {
                        helper.update(cx, |h, _| h.turn_off());
                    }
                }
            })
            .into_any_element();

        let helper_sub = if helper_available {
            Some(l(
                "打开后 macOS 仅确认一次，之后卸载 App Store 或安装器应用不再弹密码框",
                "Allow once in macOS so system apps move to Trash without password prompts",
            ))
        } else {
            Some(l(
                "仅 GitHub Releases 签名正式版内置卸载助手",
                "Available in signed GitHub Releases builds",
            ))
        };
        let mut helper_rows = vec![Self::setting_row(
            IconName::Lock,
            rgb(0xff9500),
            l(
                "卸载系统应用时不用输密码",
                "Uninstall system apps without a password",
            ),
            helper_sub,
            helper_switch,
            !helper_available,
            !needs_approval && helper_problem.is_none(),
            cx,
        )];
        if needs_approval {
            helper_rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px(px(16.))
                    .py(px(10.))
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(cx.theme().muted_foreground)
                            .child(l(
                                "还差一步：在系统设置的“登录项与扩展”里允许 Broom。",
                                "One more step: allow Broom in System Settings → Login Items & Extensions.",
                            )),
                    )
                    .child(
                        Button::new("open-li")
                            .outline()
                            .small()
                            .label(l("打开系统设置", "Open System Settings"))
                            .on_click(|_, _, _| crate::helper::open_login_items()),
                    )
                    .into_any_element(),
            );
        }
        if let Some(p) = helper_problem {
            helper_rows.push(
                div()
                    .px(px(16.))
                    .py(px(10.))
                    .text_xs()
                    .text_color(cx.theme().danger)
                    .child(p)
                    .into_any_element(),
            );
        }
        sections.push(Self::group(
            l("卸载", "Uninstalling"),
            helper_rows,
            None,
            cx,
        ));

        // 4. Updates & Version
        let checks_sw = Switch::new("checks-switch")
            .checked(checks_auto)
            .disabled(!enabled)
            .on_click({
                let updater = updater.clone();
                move |on, _, cx| updater.update(cx, |u, cx| u.set_checks_automatically(*on, cx))
            })
            .into_any_element();
        let installs_sw = Switch::new("installs-switch")
            .checked(installs_auto)
            .disabled(!enabled)
            .on_click({
                let updater = updater.clone();
                move |on, _, cx| updater.update(cx, |u, cx| u.set_installs_automatically(*on, cx))
            })
            .into_any_element();
        let check_btn = Button::new("check-now")
            .outline()
            .small()
            .label(if checking {
                l("正在检查…", "Checking…")
            } else {
                l("立即检查", "Check Now")
            })
            .disabled(checking || !enabled)
            .on_click({
                let updater = updater.clone();
                move |_, _, cx| updater.update(cx, |u, cx| u.check(true, cx))
            })
            .into_any_element();

        sections.push(Self::group(
            l("更新", "Updates"),
            vec![
                Self::setting_row(
                    IconName::RotateCw,
                    rgb(0x34c759),
                    l("自动检查更新", "Check for updates automatically"),
                    None,
                    checks_sw,
                    !enabled,
                    false,
                    cx,
                ),
                Self::setting_row(
                    IconName::Download,
                    rgb(0x0a84ff),
                    l("自动下载并安装", "Download and install automatically"),
                    None,
                    installs_sw,
                    !enabled,
                    false,
                    cx,
                ),
                Self::setting_row(
                    IconName::Info,
                    rgb(0x8e8e93),
                    l("当前版本", "Version"),
                    Some(l(
                        &format!("Broom v{current} · 上次检查：{last_checked}"),
                        &format!("Broom v{current} · Last checked: {last_checked}"),
                    )),
                    check_btn,
                    false,
                    true,
                    cx,
                ),
            ],
            (!enabled).then(|| {
                l(
                    "只有从 GitHub Releases 下载的签名正式版本会自己更新。",
                    "Only signed release builds downloaded from GitHub update themselves.",
                )
            }),
            cx,
        ));

        // Full-page Body layout matching Overview & Category views.
        div()
            .size_full()
            .overflow_y_scrollbar()
            .id("settings-body")
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(20.))
                    .max_w(px(780.))
                    .w_full()
                    .px(px(32.))
                    .pt(px(24.))
                    .pb(px(40.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .gap_4()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(12.))
                                    .child(
                                        div()
                                            .size(px(36.))
                                            .rounded(px(crate::views::components::RADIUS_WELL))
                                            .bg(cx.theme().primary.opacity(0.14))
                                            .border_1()
                                            .border_color(cx.theme().primary.opacity(0.24))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(icon_px(
                                                IconName::Settings,
                                                px(19.),
                                                cx.theme().primary,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .text_size(px(20.))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(cx.theme().foreground)
                                                    .child(l("设置", "Settings")),
                                            )
                                            .child(
                                                div()
                                                    .text_xs()
                                                    .text_color(cx.theme().muted_foreground)
                                                    .child(l(
                                                        "外观、透明度、语言、命令行工具与自动更新",
                                                        "Appearance, opacity, language, CLI tool, and updates",
                                                    )),
                                            ),
                                    ),
                            )
                            .child(meta_pill(format!("v{current}"), cx)),
                    )
                    .children(sections),
            )
    }
}
