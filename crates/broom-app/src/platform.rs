//! What the app needs from AppKit that GPUI does not provide: whether it is frontmost, whether
//! it has a window on screen, opening a link, and noticing disks that come and go.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use gpui_kit::*;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSWorkspace};

use crate::app_model::AppModel;

/// GPUI runs everything on the main thread; AppKit's shared application object lives there.
fn mtm() -> MainThreadMarker {
    // SAFETY: called only from GPUI's foreground context, which is the main thread.
    unsafe { MainThreadMarker::new_unchecked() }
}

/// Whether the user has turned on macOS System Settings -> Accessibility -> Reduce Transparency.
/// Cached with a short TTL so views can query it dozens of times per render frame without
/// repeating Objective-C FFI calls on every widget.
pub fn reduce_transparency() -> bool {
    static CACHE: Mutex<Option<(Instant, bool)>> = Mutex::new(None);
    let now = Instant::now();
    if let Ok(guard) = CACHE.lock()
        && let Some((ts, val)) = *guard
        && now.duration_since(ts) < Duration::from_millis(500)
    {
        return val;
    }
    let val = NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency();
    if let Ok(mut guard) = CACHE.lock() {
        *guard = Some((now, val));
    }
    val
}

pub fn is_active() -> bool {
    NSApplication::sharedApplication(mtm()).isActive()
}

pub fn is_hidden() -> bool {
    NSApplication::sharedApplication(mtm()).isHidden()
}

/// Brings the app to the front, as an alert does.
pub fn activate() {
    NSApplication::sharedApplication(mtm()).activate();
}

/// Opens a page or system settings URL in the person's default handler.
///
/// Runs out-of-process on a background thread so LaunchServices never blocks or spins a nested
/// run loop inside a GPUI event handler while `AppCell` is mutably borrowed.
pub fn open_url(url: &str) {
    let url = url.to_string();
    std::thread::spawn(move || {
        let _ = Command::new("/usr/bin/open").arg("-u").arg(&url).status();
    });
}

/// Reveals a file or folder in Finder, selecting it without opening it.
///
/// Runs out-of-process on a background thread because calling
/// `NSWorkspace::activateFileViewerSelectingURLs:` synchronously inside a GPUI click handler
/// spins a nested AppKit run loop (`NSServicesMenuHandler` -> `nextEventMatchingMask:`) that
/// drains the main GCD queue while `AppCell` is still mutably borrowed, causing a re-entrant
/// `RefCell` panic.
pub fn reveal_in_finder(path: &str) {
    let expanded = if let Some(rest) = path.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        PathBuf::from(home).join(rest)
    } else {
        PathBuf::from(path)
    };
    std::thread::spawn(move || {
        let mut target = expanded;
        while !target.exists() {
            let Some(parent) = target.parent() else {
                break;
            };
            target = parent.to_path_buf();
        }
        let _ = Command::new("/usr/bin/open")
            .arg("-R")
            .arg("--")
            .arg(&target)
            .status();
    });
}

/// Follows disks being plugged in and out: mounted volumes are listed every couple of seconds
/// on a background thread (volume attributes only, never folder contents). Ejections are caught
/// just before they finish, and the UI is only notified when mounted volumes actually change.
pub fn watch_external_disks(cx: &mut Context<AppModel>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let mounted = cx
                .background_spawn(async move { disk_core::volume::external_volumes() })
                .await;
            let alive = this
                .update(cx, |m, cx| m.apply_external_volumes(mounted, cx))
                .is_ok();
            if !alive {
                return;
            }
        }
    })
}

/// Whether an ordinary window is open (visible or minimized), as the Dock-icon rule needs.
pub fn has_open_window(cx: &App) -> bool {
    !cx.windows().is_empty()
}
