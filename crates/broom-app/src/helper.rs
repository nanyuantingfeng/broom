//! The helper that uninstalls apps belonging to the system without a password each time. It
//! lives inside the app and runs as root only after the person turns it on here and allows it in
//! System Settings; macOS lists it under Login Items & Extensions.

use gpui_kit::*;
use objc2::rc::Retained;
use objc2_foundation::NSString;
use objc2_service_management::{SMAppService, SMAppServiceStatus};

use disk_core::privileged::{self, helper_client};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Off,
    /// Registered, waiting for the person to allow it in System Settings.
    NeedsApproval,
    On,
}

pub struct Helper {
    /// False in demo and screenshot runs and in builds that aren't releases: nothing is registered.
    pub available: bool,
    pub state: State,
    /// Why turning it on or off failed, or why the helper that is on doesn't answer.
    pub problem: Option<String>,
    pub checking: bool,
}

impl EventEmitter<()> for Helper {}

fn service() -> Retained<SMAppService> {
    // SAFETY: plain ServiceManagement calls with owned objects.
    unsafe { SMAppService::daemonServiceWithPlistName(&NSString::from_str(privileged::PLIST_NAME)) }
}

/// Read right before a Clean Up run.
pub fn is_on() -> bool {
    // SAFETY: as above.
    unsafe { service().status() == SMAppServiceStatus::Enabled }
}

impl Helper {
    pub fn new(enabled: bool) -> Helper {
        let mut h = Helper {
            available: enabled && disk_core::update::is_release_build(),
            state: State::Off,
            problem: None,
            checking: false,
        };
        h.refresh();
        h
    }

    pub fn refresh(&mut self) {
        if !self.available {
            return;
        }
        let was = self.state;
        self.state = status();
        if self.state != was {
            self.problem = None;
        }
    }

    /// Just allowed: make sure it really starts and answers.
    pub fn verify(&mut self, cx: &mut Context<Self>) {
        self.checking = true;
        cx.notify();
        let answer = cx.background_spawn(async move { helper_client::hello(5.0) });
        cx.spawn(async move |this, cx| {
            let result = answer.await;
            this.update(cx, |h, cx| {
                h.checking = false;
                if let Err(e) = result
                    && h.state == State::On
                {
                    h.problem = Some(e.to_string());
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn turn_on(&mut self, cx: &mut Context<Self>) {
        if !self.available {
            return;
        }
        self.problem = None;
        // SAFETY: plain ServiceManagement calls with owned objects.
        unsafe {
            if let Err(e) = service().registerAndReturnError() {
                // Registered but not allowed yet is reported as an error too; the status tells them apart.
                if service().status() != SMAppServiceStatus::RequiresApproval {
                    self.problem = Some(e.localizedDescription().to_string());
                }
            }
            let was = self.state;
            self.refresh();
            if self.state == State::NeedsApproval {
                SMAppService::openSystemSettingsLoginItems();
            }
            if self.state == State::On && was != State::On {
                self.verify(cx);
            }
        }
    }

    pub fn turn_off(&mut self) {
        if !self.available {
            return;
        }
        self.problem = None;
        // SAFETY: plain ServiceManagement calls with owned objects.
        unsafe {
            if let Err(e) = service().unregisterAndReturnError() {
                self.problem = Some(e.localizedDescription().to_string());
            }
            self.refresh();
        }
    }
}

fn status() -> State {
    // SAFETY: plain ServiceManagement calls.
    unsafe {
        match service().status() {
            s if s == SMAppServiceStatus::Enabled => State::On,
            s if s == SMAppServiceStatus::RequiresApproval => State::NeedsApproval,
            _ => State::Off,
        }
    }
}

/// Opens System Settings, where the helper is allowed or turned off.
pub fn open_login_items() {
    // SAFETY: plain ServiceManagement call.
    unsafe { SMAppService::openSystemSettingsLoginItems() };
}
