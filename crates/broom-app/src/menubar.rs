//! The menu bar item: shows the Broom template icon in the macOS menu bar, handles instant
//! "Open Main Window" and "Quit Broom" actions via an unbounded async channel, and rebuilds its
//! dropdown menu only when free space, scan phase, findings revision, or available update changes.

use std::sync::OnceLock;
use std::time::Duration;

use futures::StreamExt as _;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use gpui_kit::*;
use objc2::rc::Retained;
use objc2::{AnyThread as _, define_class};
use objc2_app_kit::{NSImage, NSSquareStatusItemLength};
use objc2_foundation::{NSData, NSObject, NSSize, NSString};

use crate::app_model::{AppModel, Phase};
use crate::updater::Updater;

const TRAY_ICON_PNG: &[u8] = include_bytes!("../../../assets/tray-icon.png");

fn build_tray_icon() -> Option<Retained<NSImage>> {
    let data = NSData::with_bytes(TRAY_ICON_PNG);
    let image = NSImage::initWithData(NSImage::alloc(), &data)?;
    image.setSize(NSSize::new(18.0, 18.0));
    image.setTemplate(true);
    Some(image)
}

#[derive(Clone, Copy, Debug)]
enum MenuAction {
    OpenMainWindow,
    QuitApp,
    RefreshMenu,
}

static MENU_TX: OnceLock<UnboundedSender<MenuAction>> = OnceLock::new();

/// Triggers an immediate tray menu rebuild (e.g. after switching display language).
pub fn refresh_now() {
    if let Some(tx) = MENU_TX.get() {
        let _ = tx.unbounded_send(MenuAction::RefreshMenu);
    }
}

/// Installs the status item, wires instant menu actions, and keeps the menu fresh on state changes.
pub fn install(model: Entity<AppModel>, updater: Entity<Updater>, cx: &mut App) {
    let (tx, mut rx) = unbounded::<MenuAction>();
    let _ = MENU_TX.set(tx);

    // SAFETY: AppKit status items live on the main thread, which GPUI runs on.
    unsafe {
        let mtm = objc2::MainThreadMarker::new_unchecked();
        let item = objc2_app_kit::NSStatusBar::systemStatusBar()
            .statusItemWithLength(NSSquareStatusItemLength);
        let menu = objc2_app_kit::NSMenu::new(mtm);
        item.setMenu(Some(&menu));
        if let Some(button) = item.button(mtm) {
            button.setTitle(&NSString::from_str(""));
            if let Some(icon) = build_tray_icon() {
                button.setImage(Some(&icon));
            }
            button.setToolTip(Some(&NSString::from_str("Broom")));
        }

        let rebuild_from_model = |model: &Entity<AppModel>,
                                  updater: &Entity<Updater>,
                                  menu: &Retained<objc2_app_kit::NSMenu>,
                                  cx: &mut AsyncApp| {
            let mtm = objc2::MainThreadMarker::new_unchecked();
            let (free, phase, release) = model.update(cx, |m, cx| {
                (
                    m.volume.free,
                    m.phase.clone(),
                    updater.read(cx).release().map(|r| r.version.to_string()),
                )
            });
            let top = model.update(cx, |m, _| top_items(m));
            objc2::rc::autoreleasepool(|_| {
                rebuild_menu(menu, mtm, free, &top, &phase, release.as_deref());
            });
        };

        // Populate initial dropdown menu right away so tray actions work immediately on launch.
        let (init_free, init_phase, init_release) = {
            let m = model.read(cx);
            (
                m.volume.free,
                m.phase.clone(),
                updater.read(cx).release().map(|r| r.version.to_string()),
            )
        };
        objc2::rc::autoreleasepool(|_| {
            rebuild_menu(
                &menu,
                mtm,
                init_free,
                &[],
                &init_phase,
                init_release.as_deref(),
            );
        });

        // Keep the status item alive for the lifetime of the app.
        let _keep_item = item.clone();
        let menu_ev = menu.clone();
        let model_ev = model.clone();
        let updater_ev = updater.clone();
        // Event-driven listener: responds immediately when user clicks a tray action or switches language.
        cx.spawn(async move |cx| {
            let _item = _keep_item;
            while let Some(action) = rx.next().await {
                match action {
                    MenuAction::OpenMainWindow => {
                        cx.update(crate::open_or_focus_main_window);
                    }
                    MenuAction::QuitApp => {
                        cx.update(crate::quit_app);
                    }
                    MenuAction::RefreshMenu => {
                        rebuild_from_model(&model_ev, &updater_ev, &menu_ev, cx);
                    }
                }
            }
        })
        .detach();

        let task = cx.spawn(async move |cx| {
            let _item = item;
            let mut last_sig: Option<(u64, u64, Phase, Option<String>, bool)> = None;
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                let sig = model.update(cx, |m, cx| {
                    (
                        m.volume.free,
                        m.report_revision,
                        m.phase.clone(),
                        updater.read(cx).release().map(|r| r.version.to_string()),
                        disk_core::fmt::is_chinese(),
                    )
                });
                if last_sig.as_ref() == Some(&sig) {
                    continue;
                }
                last_sig = Some(sig);
                rebuild_from_model(&model, &updater, &menu, cx);
            }
        });
        task.detach();
    }
}

fn top_items(m: &AppModel) -> Vec<(String, u64)> {
    let mut top: Vec<(String, u64)> = m
        .things_slice()
        .iter()
        .filter(|t| {
            !matches!(
                t.kind,
                disk_core::model::ThingKind::App
                    | disk_core::model::ThingKind::Browser
                    | disk_core::model::ThingKind::System
            )
        })
        .flat_map(|t| t.items.iter().map(|i| (i.label.clone(), i.estimate)))
        .collect();
    top.sort_by_key(|(_, b)| std::cmp::Reverse(*b));
    top.truncate(3);
    top
}

/// Fills the item's menu: free space, scan status, top 3 items, Open Main Window, and Quit Broom.
///
/// SAFETY: `mtm` must be the main thread's marker and `menu` ours.
unsafe fn rebuild_menu(
    menu: &objc2::rc::Retained<objc2_app_kit::NSMenu>,
    mtm: objc2::MainThreadMarker,
    free: u64,
    top: &[(String, u64)],
    phase: &Phase,
    release: Option<&str>,
) {
    use objc2_app_kit::NSMenuItem;
    use objc2_foundation::NSString;

    menu.removeAllItems();
    let title = |s: String| NSString::from_str(&s);

    let head = NSMenuItem::new(mtm);
    head.setTitle(&title(format!(
        "{} — {}",
        disk_core::fmt::l("可用", "Free"),
        disk_core::fmt::bytes(free)
    )));
    head.setEnabled(false);
    menu.addItem(&head);

    if phase != &Phase::Idle {
        let line = NSMenuItem::new(mtm);
        line.setTitle(&title(match phase {
            Phase::Scanning { .. } => disk_core::fmt::l("扫描中…", "Scanning…"),
            _ => disk_core::fmt::l("识别中…", "Recognizing…"),
        }));
        line.setEnabled(false);
        menu.addItem(&line);
    }

    for (label, bytes) in top {
        let line = NSMenuItem::new(mtm);
        line.setTitle(&title(format!(
            "{label} — {}",
            disk_core::fmt::bytes(*bytes)
        )));
        line.setEnabled(false);
        menu.addItem(&line);
    }

    if let Some(release) = release {
        let line = NSMenuItem::new(mtm);
        line.setTitle(&title(disk_core::fmt::l(
            &format!("Broom {release} 可更新"),
            &format!("Broom {release} available"),
        )));
        line.setEnabled(false);
        menu.addItem(&line);
    }

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    let target = MENU_TARGET.get_or_init(|| {
        let t: Retained<MenuTarget> = unsafe { MenuTarget::new() };
        std::mem::forget(t.clone());
        t
    });

    let open = NSMenuItem::new(mtm);
    open.setTitle(&title(disk_core::fmt::l("打开主窗口", "Open Main Window")));
    unsafe {
        open.setTarget(Some(target.as_ref()));
        open.setAction(Some(objc2::sel!(openApp:)));
    }
    menu.addItem(&open);

    menu.addItem(&NSMenuItem::separatorItem(mtm));

    let quit = NSMenuItem::new(mtm);
    quit.setTitle(&title(disk_core::fmt::l("退出应用", "Quit Broom")));
    unsafe {
        quit.setTarget(Some(target.as_ref()));
        quit.setAction(Some(objc2::sel!(quitApp:)));
    }
    menu.addItem(&quit);
}

define_class!(
    /// AppKit target-action receiver for menu bar items.
    #[unsafe(super(NSObject))]
    #[name = "BroomMenuBarTarget"]
    struct MenuTarget;

    impl MenuTarget {
        #[unsafe(method(openApp:))]
        fn open_app(&self, _sender: Option<&objc2::runtime::AnyObject>) {
            if let Some(tx) = MENU_TX.get() {
                let _ = tx.unbounded_send(MenuAction::OpenMainWindow);
            }
        }

        #[unsafe(method(quitApp:))]
        fn quit_app(&self, _sender: Option<&objc2::runtime::AnyObject>) {
            if let Some(tx) = MENU_TX.get() {
                let _ = tx.unbounded_send(MenuAction::QuitApp);
            }
        }
    }
);

impl MenuTarget {
    objc2::extern_methods!(
        #[unsafe(method(new))]
        unsafe fn new() -> Retained<Self>;
    );
}

static MENU_TARGET: OnceLock<Retained<MenuTarget>> = OnceLock::new();
