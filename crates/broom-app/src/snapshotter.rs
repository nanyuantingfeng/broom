//! `--snapshot <dir>`: renders every section of the main window to PNG and quits. Used to check
//! the UI without screen-recording permission.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::*;

use crate::app_model::{AppModel, LiveState, Page, Phase, Section};

/// Starts the snapshot task when `--snapshot <dir>` is on the command line.
pub fn run_if_requested(model: &Entity<AppModel>, cx: &mut App) {
    let args: Vec<String> = std::env::args().collect();
    let Some(i) = args.iter().position(|a| a == "--snapshot") else {
        return;
    };
    let Some(dir) = args.get(i + 1) else { return };
    let dir = PathBuf::from(dir);
    let _ = std::fs::create_dir_all(&dir);
    if let Some(j) = args.iter().position(|a| a == "--snapshot-appearance")
        && let Some(mode) = args.get(j + 1)
    {
        let a = if mode == "dark" {
            crate::preferences::Appearance::Dark
        } else {
            crate::preferences::Appearance::Light
        };
        crate::preferences::Appearance::apply(a, cx);
    }
    // --snapshot-size 1440x900 sets the window's content size.
    let external = args.iter().any(|a| a == "--snapshot-external");
    model.update(cx, |m, cx| {
        let task = cx.spawn(async move |this, cx| {
            // Settled: results shown, following the disk, no background refresh half done (or 2 minutes).
            let deadline = fmtx_now() + 120.0;
            while this
                .read_with(cx, |m, _| {
                    m.report.is_none()
                        || m.phase != Phase::Idle
                        || m.live_state != LiveState::Live
                        || m.refreshing
                })
                .unwrap_or(true)
            {
                if fmtx_now() > deadline {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(200))
                    .await;
            }
            crate::platform::activate();
            for s in ALL_SECTIONS {
                this.update(cx, |m, cx| m.set_page(Page::Section(s), cx))
                    .ok();
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                capture(&dir.join(format!("{}.png", raw_name(s))), external);
            }
            if let Ok(Some(id)) = this.update(cx, |m, cx| {
                m.externals.first().map(|d| d.read(cx).id.clone())
            }) {
                this.update(cx, |m, cx| {
                    m.set_page(Page::Disk(id.clone()), cx);
                    m.set_show_disk_map(false, cx);
                })
                .ok();
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                capture(&dir.join("external.png"), external);
                this.update(cx, |m, cx| m.set_show_disk_map(true, cx)).ok();
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                capture(&dir.join("external-map.png"), external);
                this.update(cx, |m, cx| m.set_show_disk_map(false, cx)).ok();
            }
            this.update(cx, |m, cx| {
                m.set_page(Page::Section(Section::Overview), cx);
                m.confirm_clean_up(None, None, cx);
            })
            .ok();
            cx.background_executor()
                .timer(Duration::from_millis(900))
                .await;
            capture(&dir.join("clean-sheet.png"), external);
            this.update(cx, |m, cx| m.close_confirm(cx)).ok();
            this.update(cx, |m, cx| m.open_settings(cx)).ok();
            cx.background_executor()
                .timer(Duration::from_millis(700))
                .await;
            capture(&dir.join("settings.png"), external);
            this.update(cx, |m, cx| m.close_settings(cx)).ok();
            // Only made-up data: anywhere else this would really clean.
            let demo = this.read_with(cx, |m, _| m.is_demo()).unwrap_or(false);
            if demo {
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                this.update(cx, |m, cx| m.clean(cx)).ok();
                // A few items in, so the ring is part filled, on a big item: it runs longest, so the
                // title has finished changing when the shot is taken.
                for _ in 0..300 {
                    let done = this
                        .read_with(cx, |m, _| match &m.clean_run {
                            Some(r) if r.finished() => true,
                            Some(r) => {
                                r.settled() >= 3
                                    && r.current().map(|c| c.item.estimate).unwrap_or(0)
                                        >= 10_000_000_000
                            }
                            None => false,
                        })
                        .unwrap_or(true);
                    if done {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(50))
                        .await;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(700))
                    .await;
                capture(&dir.join("cleaning.png"), external);
                for _ in 0..600 {
                    if this
                        .read_with(cx, |m, _| {
                            m.clean_run.as_ref().is_none_or(CleanRun::finished)
                        })
                        .unwrap_or(true)
                    {
                        break;
                    }
                    cx.background_executor()
                        .timer(Duration::from_millis(100))
                        .await;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(1500))
                    .await;
                capture(&dir.join("cleaned.png"), external);
            }
            cx.update(|cx| cx.quit());
        });
        m.snapshot_task = Some(task);
    });
}

fn fmtx_now() -> f64 {
    disk_core::fmt::now()
}

const ALL_SECTIONS: [Section; 11] = [
    Section::Overview,
    Section::Project,
    Section::Media,
    Section::DevCache,
    Section::Model,
    Section::LargeFiles,
    Section::Apps,
    Section::AppData,
    Section::Browsers,
    Section::Disk,
    Section::Timeline,
];

fn raw_name(s: Section) -> &'static str {
    match s {
        Section::Overview => "overview",
        Section::Project => "project",
        Section::Media => "media",
        Section::DevCache => "devCache",
        Section::Model => "model",
        Section::LargeFiles => "largeFiles",
        Section::Apps => "apps",
        Section::AppData => "appData",
        Section::Browsers => "browsers",
        Section::Disk => "disk",
        Section::Timeline => "timeline",
    }
}

use crate::app_model::CleanRun;

/// Captures the window's screen region with `screencapture` (screen-recording permission), which
/// Liquid Glass needs because a single-window capture leaves the background white.
fn capture(path: &std::path::Path, external: bool) {
    if external {
        // Another process takes the shot: we write "<png>.region" (x,y,w,h, top-left origin) and wait.
        let region = format!("{}.region", path.display());
        let _ = std::fs::write(&region, "0,0,1220,790");
        for _ in 0..150 {
            if path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_file(&region);
        return;
    }
    let _ = std::process::Command::new("/usr/sbin/screencapture")
        .args(["-x", "-R120,90,1220,790", path.to_string_lossy().as_ref()])
        .status();
}
