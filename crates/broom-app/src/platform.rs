//! What the app needs from AppKit that GPUI does not provide: whether it is frontmost, whether
//! it has a window on screen, opening a link, and noticing disks that come and go.

use std::time::Duration;

use gpui_kit::*;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSWorkspace};
use objc2_foundation::{NSArray, NSString, NSURL};

use crate::app_model::AppModel;

/// GPUI runs everything on the main thread; AppKit's shared application object lives there.
fn mtm() -> MainThreadMarker {
    // SAFETY: called only from GPUI's foreground context, which is the main thread.
    unsafe { MainThreadMarker::new_unchecked() }
}

/// Whether the user has turned on macOS System Settings -> Accessibility -> Reduce Transparency.
pub fn reduce_transparency() -> bool {
    NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceTransparency()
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

/// Opens a page in the person's browser.
pub fn open_url(url: &str) {
    if let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Reveals a file or folder in Finder, selecting it without opening it.
pub fn reveal_in_finder(path: &str) {
    let url = NSURL::fileURLWithPath(&NSString::from_str(path));
    let urls = NSArray::from_retained_slice(&[url]);
    NSWorkspace::sharedWorkspace().activateFileViewerSelectingURLs(&urls);
}

/// Follows disks being plugged in and out: mounted volumes are listed every couple of seconds
/// (volume attributes only, never folder contents). Ejections are caught just before they finish.
pub fn watch_external_disks(cx: &mut Context<AppModel>) -> Task<()> {
    cx.spawn(async move |this, cx| {
        loop {
            cx.background_executor().timer(Duration::from_secs(2)).await;
            let alive = this.update(cx, |m, cx| m.refresh_externals(cx)).is_ok();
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
