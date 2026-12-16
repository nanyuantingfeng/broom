//! Keeps Broom current from GitHub Releases. It checks about once a day, downloads a newer
//! version in the background, and installs it when nobody is looking (or on quit).

use std::time::Duration;

use gpui_kit::*;
use objc2::rc::Retained;
use objc2_foundation::{NSDate, NSString, NSUserDefaults};

use disk_core::fmt::{l, now};
use disk_core::update::{self, AppVersion, Release, UpdateError};

use crate::app_model::{Alert, AlertAction, AlertButton, AppModel, Phase};
use crate::platform;

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Idle,
    /// A newer version, not downloaded yet.
    Available(Release),
    Downloading(Release),
    /// Downloaded and checked: installing is a rename.
    Ready(Release, String),
    Installing(Release),
    /// On disk already; this process is the old version until it relaunches.
    Installed(Release),
}

pub struct Updater {
    pub state: State,
    pub checking: bool,
    /// Why the version on offer didn't install, shown on the card.
    pub problem: Option<String>,
    /// Asked to relaunch while a scan or cleanup ran: relaunches when it ends.
    pub relaunch_pending: bool,
    pub checks_automatically: bool,
    pub installs_automatically: bool,
    pub last_check: Option<f64>,
    pub current: AppVersion,
    /// Release builds update themselves; dev builds, demo and screenshot runs don't.
    pub enabled: bool,
    /// Why this copy can't replace itself (running from a disk image, no permission), or None.
    pub blocker: Option<String>,
    /// The folder the app bundle (or program) lives in.
    pub installed: String,
    next_check: f64,
    /// A version that failed its checks or its install: the background leaves it alone.
    gave_up_on: Option<AppVersion>,
    model: Option<WeakEntity<AppModel>>,
    poll_task: Option<Task<()>>,
    work_task: Option<Task<()>>,
}

impl EventEmitter<()> for Updater {}

const INTERVAL: f64 = 24.0 * 3600.0;
const RETRY: f64 = 3600.0;

fn defaults() -> Retained<NSUserDefaults> {
    NSUserDefaults::standardUserDefaults()
}

fn get_bool(key: &str) -> Option<bool> {
    defaults()
        .objectForKey(&NSString::from_str(key))
        .and_then(|o| o.downcast::<objc2_foundation::NSNumber>().ok())
        .map(|n| n.boolValue())
}

fn set_bool(key: &str, v: bool) {
    defaults().setBool_forKey(v, &NSString::from_str(key));
}

fn get_date(key: &str) -> Option<f64> {
    defaults()
        .objectForKey(&NSString::from_str(key))
        .and_then(|o| o.downcast::<NSDate>().ok())
        .map(|d| d.timeIntervalSince1970())
}

fn set_date(key: &str, v: f64) {
    // SAFETY: plain Foundation calls with owned objects.
    unsafe {
        defaults().setObject_forKey(
            Some(&NSDate::dateWithTimeIntervalSince1970(v)),
            &NSString::from_str(key),
        );
    }
}

impl Updater {
    pub fn new(enabled: bool) -> Updater {
        let current =
            AppVersion::new(env!("CARGO_PKG_VERSION")).unwrap_or(AppVersion { parts: vec![0] });
        let installed = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_string_lossy().into_owned()))
            .unwrap_or_default();
        Updater {
            state: State::Idle,
            checking: false,
            problem: None,
            relaunch_pending: false,
            checks_automatically: get_bool("updates.check").unwrap_or(true),
            installs_automatically: get_bool("updates.install").unwrap_or(true),
            last_check: get_date("updates.lastCheck"),
            current,
            enabled: enabled && update::is_release_build(),
            blocker: update::blocker(&installed),
            installed,
            next_check: now(),
            gave_up_on: None,
            model: None,
            poll_task: None,
            work_task: None,
        }
    }

    /// The version on offer, while there is one.
    pub fn release(&self) -> Option<&Release> {
        match &self.state {
            State::Available(r)
            | State::Downloading(r)
            | State::Ready(r, _)
            | State::Installing(r)
            | State::Installed(r) => Some(r),
            State::Idle => None,
        }
    }

    pub fn is_working(&self) -> bool {
        matches!(self.state, State::Downloading(_) | State::Installing(_)) || self.checking
    }

    /// Both switches on: downloads and installs happen without asking.
    fn installs_on_its_own(&self) -> bool {
        self.checks_automatically && self.installs_automatically
    }

    pub fn set_checks_automatically(&mut self, on: bool, cx: &mut Context<Self>) {
        self.checks_automatically = on;
        set_bool("updates.check", on);
        if on {
            self.next_check = now();
        }
        cx.notify();
    }

    pub fn set_installs_automatically(&mut self, on: bool, cx: &mut Context<Self>) {
        self.installs_automatically = on;
        set_bool("updates.install", on);
        if on {
            self.next_check = now();
        }
        cx.notify();
    }

    pub fn start(&mut self, model: &Entity<AppModel>, cx: &mut Context<Self>) {
        self.model = Some(model.downgrade());
        if !self.enabled {
            return;
        }
        self.next_check = self.last_check.map_or(now(), |t| t + INTERVAL);
        let dir = downloads();
        let current = self.current.clone();
        cx.background_spawn(async move { update::prune_downloads(&dir, &current) })
            .detach();
        let task = cx.spawn(async move |this, cx| {
            // Let the launch settle (index load, live catch-up) first.
            cx.background_executor()
                .timer(Duration::from_secs(30))
                .await;
            loop {
                if this.update(cx, |u, cx| u.tick(cx)).is_err() {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
            }
        });
        self.poll_task = Some(task);
    }

    fn tick(&mut self, cx: &mut Context<Self>) {
        if self.checks_automatically && now() >= self.next_check && !self.is_working() {
            self.check(false, cx);
        }
        // The download lives in Caches, which Clean Up can empty: then it has to be fetched again.
        if let State::Ready(r, archive) = &self.state
            && !std::path::Path::new(archive).exists()
        {
            let r = r.clone();
            self.state = State::Available(r);
            if self.installs_automatically {
                self.next_check = now();
            }
        }
        if self.relaunch_pending {
            self.relaunch(cx);
            return;
        }
        let ready = matches!(self.state, State::Ready(_, _));
        if self.installs_on_its_own() && self.is_unattended(cx) && ready {
            let not_given_up = matches!(&self.state, State::Ready(r, _) if self.gave_up_on.as_ref() != Some(&r.version));
            if not_given_up {
                self.install(false, cx);
            }
        }
    }

    /// Looks for a newer release. Asked from the menu, it says what it found and offers to install.
    pub fn check(&mut self, user_initiated: bool, cx: &mut Context<Self>) {
        if !self.enabled {
            if user_initiated {
                self.alert(
                    l("这个版本不会自己更新", "This copy doesn't update itself"),
                    l(
                        "只有从 GitHub Releases 下载的正式版本会自己更新。",
                        "Only release builds downloaded from GitHub update themselves.",
                    ),
                    cx,
                );
            }
            return;
        }
        if self.is_working() {
            return;
        }
        if let State::Installed(r) = self.state.clone() {
            if user_initiated {
                self.offer(&r, cx);
            }
            return;
        }
        self.checking = true;
        cx.notify();
        let user_agent = format!("Broom/{} (macOS)", self.current);
        let answer = cx.background_spawn(async move { update::latest(&user_agent) });
        let task = cx.spawn(async move |this, cx| match answer.await {
            Err(e) => {
                this.update(cx, |u, cx| {
                    u.checking = false;
                    u.next_check = now() + RETRY;
                    if user_initiated {
                        u.failed(&e.to_string(), cx);
                    }
                    cx.notify();
                })
                .ok();
            }
            Ok(r) => {
                this.update(cx, |u, cx| {
                    u.checking = false;
                    u.last_check = Some(now());
                    set_date("updates.lastCheck", now());
                    u.next_check = now() + INTERVAL;
                    if r.version <= u.current {
                        u.state = State::Idle;
                        if user_initiated {
                            u.alert(
                                l("已经是最新版本", "You're up to date"),
                                l(
                                    &format!("Broom {} 是最新版本。", u.current),
                                    &format!("Broom {} is the newest version.", u.current),
                                ),
                                cx,
                            );
                        }
                    } else {
                        u.offer_or_download(r, user_initiated, cx);
                    }
                    cx.notify();
                })
                .ok();
            }
        });
        self.work_task = Some(task);
    }

    fn offer_or_download(&mut self, r: Release, user_initiated: bool, cx: &mut Context<Self>) {
        if self.release().map(|x| &x.version) != Some(&r.version) {
            self.problem = None;
        }
        let already = matches!(&self.state, State::Ready(have, archive) if have.version == r.version && std::path::Path::new(archive).exists());
        if already {
            if user_initiated {
                self.offer(&r, cx);
            }
        } else if self.blocker.is_some()
            || (!user_initiated
                && (!self.installs_on_its_own() || self.gave_up_on.as_ref() == Some(&r.version)))
        {
            self.state = State::Available(r.clone());
            if user_initiated {
                self.offer(&r, cx);
            }
        } else {
            self.download(r, user_initiated, cx);
        }
    }

    /// Downloads and checks the update, so a bad one is never left waiting to be installed.
    fn download(&mut self, r: Release, asked: bool, cx: &mut Context<Self>) {
        self.state = State::Downloading(r.clone());
        cx.notify();
        let (dir, user_agent, installed) = (
            downloads(),
            format!("Broom/{} (macOS)", self.current),
            self.installed.clone(),
        );
        let r2 = r.clone();
        let work = cx.background_spawn(async move {
            let r = r2;
            let archive = update::download(&r, &dir, &user_agent)?;
            // Expanding it once proves the archive is sound; the install expands it again next to
            // the installed app.
            let app = update::unpack(&archive, &r.version, &installed)?;
            let _ = std::fs::remove_dir_all(
                std::path::Path::new(&app)
                    .parent()
                    .unwrap_or(std::path::Path::new("/")),
            );
            Ok::<String, UpdateError>(archive)
        });
        let task = cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |u, cx| match result {
                Ok(archive) => {
                    u.state = State::Ready(r.clone(), archive);
                    u.problem = None;
                    cx.notify();
                    if asked {
                        u.offer(&r, cx);
                    }
                }
                Err(e) => {
                    u.state = State::Available(r.clone());
                    u.note(e, &r, asked, cx);
                }
            })
            .ok();
        });
        self.work_task = Some(task);
    }

    /// The card's and the alert's button: download if needed, install, reopen.
    pub fn update(&mut self, cx: &mut Context<Self>) {
        if let Some(blocker) = &self.blocker {
            let _ = blocker;
            platform::open_url(update::RELEASES_PAGE);
            return;
        }
        if let State::Ready(r, archive) = &self.state.clone()
            && !std::path::Path::new(archive).exists()
        {
            self.state = State::Available(r.clone());
        }
        match self.state.clone() {
            State::Available(r) => self.download(r, true, cx),
            State::Ready(..) => {
                self.relaunch_pending = true;
                self.install(true, cx);
            }
            _ => self.relaunch(cx),
        }
    }

    fn install(&mut self, asked: bool, cx: &mut Context<Self>) {
        let State::Ready(r, archive) = self.state.clone() else {
            return;
        };
        self.state = State::Installing(r.clone());
        cx.notify();
        let installed = self.installed.clone();
        let version = r.version.clone();
        let work =
            cx.background_spawn(async move { update::install(&archive, &version, &installed) });
        let task = cx.spawn(async move |this, cx| {
            let result = work.await;
            this.update(cx, |u, cx| match result {
                Ok(()) => {
                    u.state = State::Installed(r.clone());
                    u.problem = None;
                    cx.notify();
                    if u.relaunch_pending {
                        u.relaunch(cx);
                    }
                }
                Err(e) => {
                    u.relaunch_pending = false;
                    u.state = State::Available(r.clone());
                    u.note(e, &r, asked, cx);
                }
            })
            .ok();
        });
        self.work_task = Some(task);
    }

    /// Reopens as the installed version, after any scan or cleanup in progress. Reopened with no
    /// window open, it stays in the menu bar.
    pub fn relaunch(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Installed(_)) {
            self.relaunch_pending = false;
            return;
        }
        if self.is_busy(cx) {
            self.relaunch_pending = true;
            return;
        }
        self.relaunch_pending = false;
        let args: Vec<String> = if self.has_open_window(cx) {
            Vec::new()
        } else {
            vec!["--hidden".into()]
        };
        let installed = self.installed.clone();
        match update::relaunch(&installed, &args) {
            Ok(()) => {
                cx.quit();
            }
            Err(e) => self.failed(&e.error_description(), cx),
        }
    }

    /// Quitting with an update downloaded installs it, so the next launch is the new version.
    pub fn install_on_quit(&mut self) {
        let State::Ready(r, archive) = &self.state else {
            return;
        };
        if !self.enabled
            || !self.installs_on_its_own()
            || self.gave_up_on.as_ref() == Some(&r.version)
        {
            return;
        }
        let _ = update::install(archive, &r.version, &self.installed);
    }

    /// Network trouble is retried in an hour. A version that fails its own checks is left alone
    /// until a newer one comes out or you ask again.
    fn note(&mut self, error: UpdateError, r: &Release, asked: bool, cx: &mut Context<Self>) {
        self.next_check = now() + RETRY;
        if matches!(
            error,
            UpdateError::Signature(_)
                | UpdateError::WrongApp(_)
                | UpdateError::Unpack(_)
                | UpdateError::CannotReplace(_)
        ) {
            self.gave_up_on = Some(r.version.clone());
            self.problem = Some(error.error_description());
        }
        if asked {
            let text = error.error_description();
            self.failed(&text, cx);
        } else {
            cx.notify();
        }
    }

    /// Something is running that a relaunch would cut short.
    pub fn is_busy(&self, cx: &App) -> bool {
        let Some(model) = &self.model else {
            return false;
        };
        let Some(m) = model.upgrade() else {
            return false;
        };
        let m = m.read(cx);
        let Phase::Idle = m.phase else { return true };
        if m.refreshing || m.confirming {
            return true;
        }
        m.externals.iter().any(|d| d.read(cx).is_busy())
    }

    /// Nobody would notice a relaunch: the app is in the background, not hidden, with no window,
    /// and nothing is running.
    fn is_unattended(&self, cx: &App) -> bool {
        !self.is_busy(cx)
            && !platform::is_active()
            && !platform::is_hidden()
            && !platform::has_open_window(cx)
    }

    fn has_open_window(&self, cx: &App) -> bool {
        let _ = cx;
        platform::has_open_window(cx)
    }

    // ---- alerts

    fn offer(&mut self, r: &Release, cx: &mut Context<Self>) {
        let installed = matches!(self.state, State::Installed(_));
        let title = if installed {
            l(
                &format!("Broom {} 已经装好", r.version),
                &format!("Broom {} is installed", r.version),
            )
        } else {
            l(
                &format!("Broom {} 可以更新了", r.version),
                &format!("Broom {} is available", r.version),
            )
        };
        let (text, buttons) = match &self.blocker {
            Some(blocker) => (
                l(
                    &format!("你现在用的是 {}。", self.current),
                    &format!("You have {}. ", self.current),
                ) + blocker,
                vec![
                    AlertButton {
                        title: l("打开下载页", "Open Download Page"),
                        action: AlertAction::OpenUrl(update::RELEASES_PAGE.to_string()),
                    },
                    AlertButton {
                        title: l("稍后", "Later"),
                        action: AlertAction::Close,
                    },
                ],
            ),
            None => (
                l(
                    &format!(
                        "你现在用的是 {}。重新打开只要一两秒，扫描结果都会保留。",
                        self.current
                    ),
                    &format!(
                        "You have {}. Relaunching takes a second or two, and scan results are kept.",
                        self.current
                    ),
                ) + &if self.installs_on_its_own() {
                    l(
                        "选「稍后」的话，下次退出时装上。",
                        " If you choose Later, it installs when you quit.",
                    )
                } else {
                    String::new()
                },
                vec![
                    AlertButton {
                        title: l("重新打开并更新", "Relaunch and Update"),
                        action: AlertAction::Update,
                    },
                    AlertButton {
                        title: l("稍后", "Later"),
                        action: AlertAction::Close,
                    },
                    AlertButton {
                        title: l("更新内容", "Release Notes"),
                        action: AlertAction::OpenUrl(r.page.clone()),
                    },
                ],
            ),
        };
        self.alert_buttons(title, text, buttons, cx);
    }

    fn failed(&mut self, text: &str, cx: &mut Context<Self>) {
        self.alert_buttons(
            l("没能更新", "Couldn't update"),
            text.to_string(),
            vec![
                AlertButton {
                    title: l("好", "OK"),
                    action: AlertAction::Close,
                },
                AlertButton {
                    title: l("打开下载页", "Open Download Page"),
                    action: AlertAction::OpenUrl(update::RELEASES_PAGE.to_string()),
                },
            ],
            cx,
        );
    }

    fn alert(&mut self, title: String, text: String, cx: &mut Context<Self>) {
        self.alert_buttons(
            title,
            text,
            vec![AlertButton {
                title: "OK".into(),
                action: AlertAction::Close,
            }],
            cx,
        );
    }

    /// Alerts go through the model, which shows them in the window and hands the answer back.
    fn alert_buttons(
        &mut self,
        title: String,
        text: String,
        buttons: Vec<AlertButton>,
        cx: &mut Context<Self>,
    ) {
        let Some(model) = self.model.as_ref().and_then(WeakEntity::upgrade) else {
            return;
        };
        platform::activate();
        model.update(cx, |m, cx| {
            m.alert = Some(Alert {
                title,
                text,
                buttons,
            });
            cx.notify();
        });
    }
}

/// `~/Library/Caches/com.broom.Broom/Updates`.
pub fn downloads() -> String {
    let home = disk_core::paths::home_dir();
    format!("{home}/Library/Caches/com.broom.Broom/Updates")
}
