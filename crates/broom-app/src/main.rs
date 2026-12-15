//! Broom, the desktop app. The engine is `disk_core`; this crate is its window.

mod app_model;
mod command_line_tool;
mod demo;
mod external_disk;
mod helper;
mod menubar;
mod platform;
mod preferences;
mod snapshotter;
mod updater;
mod views;

use std::borrow::Cow;

use gpui_kit::*;
use views::root::RootView;

use crate::app_model::AppModel;

// Embed only the ~38 Lucide icons Broom actually renders instead of all 1,600+ SVGs.
gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Activity,
        AppWindowMac,
        Bot,
        Check,
        ChevronDown,
        ChevronRight,
        ChevronUp,
        CircleCheck,
        CircleX,
        Clapperboard,
        Cpu,
        Disc,
        Download,
        FileArchive,
        FileBox,
        Folder,
        FolderOpen,
        FolderX,
        Gauge,
        Globe,
        Hammer,
        Hand,
        HardDrive,
        Info,
        Layers,
        LayoutGrid,
        Lock,
        MessageSquare,
        Monitor,
        Moon,
        Package,
        PanelLeft,
        RotateCw,
        Search,
        Settings,
        Shield,
        Sparkles,
        Sun,
        Trash,
        TrendingUp,
        TriangleAlert,
        Weight,
        X,
    ]
);

struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Ok(Some(data)) = ExtraIcons.load(path) {
            return Ok(Some(data));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut out = ExtraIcons.list(path)?;
        out.extend(gpui_kit::assets::Assets.list(path)?);
        Ok(out)
    }
}

struct AppHandles {
    model: Entity<AppModel>,
    updater: Entity<updater::Updater>,
}

impl Global for AppHandles {}

fn desired_window_background() -> WindowBackgroundAppearance {
    if platform::reduce_transparency()
        || preferences::WindowOpacity::current_pct() >= preferences::WindowOpacity::MAX_PCT
    {
        WindowBackgroundAppearance::Opaque
    } else {
        WindowBackgroundAppearance::Blurred
    }
}

fn main_window_options() -> WindowOptions {
    let mut options = gpui_kit::component::TitleBar::window_options();
    options.window_background = desired_window_background();
    options.window_bounds = Some(WindowBounds::Windowed(Bounds {
        origin: Point {
            x: px(120.),
            y: px(90.),
        },
        size: size(px(960.), px(790.)),
    }));
    options.window_min_size = Some(size(px(960.), px(640.)));
    options.titlebar = Some(TitlebarOptions {
        title: None,
        appears_transparent: true,
        traffic_light_position: Some(point(px(16.), px(16.))),
    });
    options
}

fn spawn_main_window(
    model: Entity<AppModel>,
    updater: Entity<updater::Updater>,
    hidden: bool,
    cx: &mut App,
) {
    let options = main_window_options();
    cx.open_window(options, move |window, cx| {
        window.set_background_appearance(desired_window_background());
        if preferences::Appearance::saved() == preferences::Appearance::System {
            gpui_kit::component::theme::Theme::sync_system_appearance(Some(window), cx);
            preferences::apply_brand_tokens(cx);
        }
        if !hidden {
            cx.activate(true);
            window.activate_window();
        }
        let view = cx.new(|cx| {
            cx.subscribe(&model, |_, _, _, cx| cx.notify()).detach();
            cx.subscribe(&updater, |_, _, _, cx| cx.notify()).detach();
            RootView::new(model, updater, hidden, cx)
        });
        // Override gpui-component RootPlugin's default opaque `tokens.background` fill so macOS
        // `WindowBackgroundAppearance::Blurred` actually shines through our glass surfaces.
        cx.new(|cx| gpui_kit::base::Root::new(view, window, cx).bg(transparent_black()))
    })
    .detach_and_log_err(cx);
}

/// Brings the existing main window to the front (unhiding/deminiaturizing if needed),
/// or reopens a fresh main window sharing the live `AppModel` if it was closed.
pub fn open_or_focus_main_window(cx: &mut App) {
    // SAFETY: GPUI runs UI callbacks on the macOS main thread.
    unsafe {
        let mtm = objc2::MainThreadMarker::new_unchecked();
        let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
        app.unhide(None);
        for win in app.windows().iter() {
            if win.isMiniaturized() {
                win.deminiaturize(None);
            }
        }
    }
    cx.activate(true);

    let handles = cx.windows();
    if handles.is_empty() {
        if let Some(h) = cx.try_global::<AppHandles>() {
            let model = h.model.clone();
            let updater = h.updater.clone();
            spawn_main_window(model, updater, false, cx);
        }
    } else {
        for handle in handles {
            let _ = handle.update(cx, |_, window, _| {
                window.activate_window();
            });
        }
    }
}

/// Persists state, installs any staged update on quit, and terminates the app cleanly.
pub fn quit_app(cx: &mut App) {
    if let Some(h) = cx.try_global::<AppHandles>() {
        let model = h.model.clone();
        let updater = h.updater.clone();
        model.update(cx, |m, _| m.save_now());
        updater.update(cx, |u, _| u.install_on_quit());
    }
    cx.quit();
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    // Screenshot and demo runs never read folders macOS would ask about, and never update.
    let staged = args.iter().any(|a| a == "--snapshot" || a == "--demo");
    if staged {
        disk_core::privacy::ALWAYS_SKIP.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let hidden = args.iter().any(|a| a == "--hidden");
    let app = application().with_assets(AppAssets);
    app.on_reopen(|cx| {
        open_or_focus_main_window(cx);
    });
    app.run(move |cx: &mut App| {
        gpui_kit::init(cx);
        cx.bind_keys([
            KeyBinding::new("cmd-q", Quit, None),
            KeyBinding::new("cmd-r", Rescan, None),
            KeyBinding::new("cmd-,", OpenSettings, None),
            KeyBinding::new("escape", DismissOverlay, None),
        ]);
        cx.on_action(|_: &Quit, cx| {
            quit_app(cx);
        });
        cx.on_action(|_: &Rescan, cx| {
            if let Some(h) = cx.try_global::<AppHandles>() {
                let model = h.model.clone();
                model.update(cx, |m, cx| m.rescan_current(cx));
            }
        });
        cx.on_action(|_: &OpenSettings, cx| {
            open_or_focus_main_window(cx);
            if let Some(h) = cx.try_global::<AppHandles>() {
                let model = h.model.clone();
                model.update(cx, |m, cx| m.open_settings(cx));
            }
        });
        cx.on_action(|_: &CheckForUpdates, cx| {
            if let Some(h) = cx.try_global::<AppHandles>() {
                let updater = h.updater.clone();
                updater.update(cx, |u, cx| u.check(true, cx));
            }
        });
        cx.on_action(|_: &DismissOverlay, cx| {
            if let Some(h) = cx.try_global::<AppHandles>() {
                let model = h.model.clone();
                model.update(cx, |m, cx| {
                    if m.alert.is_some() {
                        m.answer_alert(0, cx);
                    } else if m.confirming {
                        m.close_confirm(cx);
                    } else if m.page == app_model::Page::Settings {
                        m.close_settings(cx);
                    }
                });
            }
        });
        preferences::Appearance::apply(preferences::Appearance::saved(), cx);
        preferences::Language::apply(preferences::Language::saved(), cx);
        let model = cx.new(AppModel::new);
        let updater = cx.new(|_| updater::Updater::new(!staged));
        let helper = cx.new(|_| helper::Helper::new(!staged));
        model.update(cx, |m, _| {
            m.updater = Some(updater.clone());
            m.helper = Some(helper.clone());
        });
        cx.set_global(AppHandles {
            model: model.clone(),
            updater: updater.clone(),
        });
        updater.update(cx, |u, cx| u.start(&model, cx));
        menubar::install(model.clone(), updater.clone(), cx);
        cx.set_menus(app_menus());
        spawn_main_window(model.clone(), updater.clone(), hidden, cx);
        model.update(cx, |m, cx| {
            if args.iter().any(|a| a == "--demo") {
                m.start_demo(cx);
            } else {
                m.start(cx);
            }
        });
        snapshotter::run_if_requested(&model, cx);
    });
}

actions!(
    broom,
    [Rescan, CheckForUpdates, OpenSettings, DismissOverlay, Quit]
);

pub fn app_menus() -> Vec<Menu> {
    vec![file_menu(), help_menu()]
}

fn file_menu() -> Menu {
    use disk_core::fmt::l;
    Menu {
        name: "Broom".into(),
        disabled: false,
        items: vec![
            MenuItem::action(l("检查更新…", "Check for Updates…"), CheckForUpdates),
            MenuItem::separator(),
            MenuItem::action(l("重新扫描", "Rescan"), Rescan),
            MenuItem::separator(),
            MenuItem::action(l("设置…", "Settings…"), OpenSettings),
            MenuItem::separator(),
            MenuItem::action(l("退出 Broom", "Quit Broom"), Quit),
        ],
    }
}

fn help_menu() -> Menu {
    use disk_core::fmt::l;
    Menu {
        name: l("帮助", "Help").into(),
        disabled: false,
        items: vec![MenuItem::action(
            l("Broom 指南", "Broom Guide"),
            OpenSettings,
        )],
    }
}
