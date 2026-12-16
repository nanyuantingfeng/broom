//! `broom`, the command line, is inside the app (`Contents/Helpers/broom`), so it comes with every
//! install and updates with the app. Homebrew's cask links it into Homebrew's bin folder; for a
//! copy dragged from the disk image, Settings links it into `/usr/local/bin`, which every shell
//! searches (`/etc/paths`), with an administrator password.

use disk_core::fmt::l;
use disk_core::paths;
use disk_core::shell;
use gpui_kit::AppContext as _;

/// The link Settings makes and removes.
pub const LINK: &str = "/usr/local/bin/broom";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A link to the program inside a Broom app.
    App,
    /// Homebrew's separate `broom` formula: it doesn't update with the app.
    Formula,
    /// A program put there by hand, from the CLI download: it doesn't update either.
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Copy {
    pub path: String,
    pub kind: Kind,
    /// A link to something that is no longer there, such as an app that was moved.
    pub broken: bool,
}

impl Copy {
    /// The copy that updates with the app, if a shell can find one.
    pub fn current(&self) -> bool {
        self.kind == Kind::App && !self.broken
    }
}

pub struct CommandLineTool {
    /// The program inside this app; None in a build without it.
    pub bundled: Option<String>,
    pub copies: Vec<Copy>,
    pub is_working: bool,
    /// Why installing or removing failed.
    pub problem: Option<String>,
    app_in_place: bool,
    task: Option<gpui_kit::Task<()>>,
}

/// Homebrew's bin on Apple silicon, the one in `/etc/paths` (and Homebrew's on Intel), and `~/.local/bin`.
fn places() -> Vec<String> {
    [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        &format!("{}/.local/bin", paths::home_dir()),
    ]
    .into_iter()
    .map(|p| format!("{p}/broom"))
    .collect()
}

impl CommandLineTool {
    pub fn new() -> CommandLineTool {
        let exe = std::env::current_exe().ok();
        let app_in_place = exe.as_ref().is_none_or(|p| {
            let s = p.to_string_lossy();
            !s.contains("/AppTranslocation/") && !s.starts_with("/Volumes/")
        });
        let bundled = exe.and_then(|exe| {
            // Inside Broom.app: Contents/MacOS/Broom -> Contents/Helpers/broom.
            // In cargo target/ builds: sibling `broom` binary next to `broom-app`.
            let candidates = [
                exe.parent()
                    .and_then(|d| d.parent())
                    .map(|c| c.join("Helpers/broom")),
                exe.parent().map(|d| d.join("broom")),
            ];
            candidates.into_iter().flatten().find_map(|p| {
                let s = p.to_string_lossy().into_owned();
                paths::exists(&s).then_some(s)
            })
        });
        let mut t = CommandLineTool {
            bundled,
            copies: Vec::new(),
            is_working: false,
            problem: None,
            app_in_place,
            task: None,
        };
        t.refresh();
        t
    }

    /// The copy that updates with the app, if a shell can find one.
    pub fn installed(&self) -> Option<&Copy> {
        self.copies.iter().find(|c| c.current())
    }

    /// Run from the disk image or from Downloads (App Translocation), the app sits at a path that
    /// goes away: a link to it would break.
    pub fn app_is_in_place(&self) -> bool {
        self.app_in_place
    }

    /// Installing replaces what is at `/usr/local/bin/broom`, except Homebrew's own link there (Intel Macs).
    pub fn can_install(&self) -> bool {
        self.bundled.is_some()
            && self.app_is_in_place()
            && !self
                .copies
                .iter()
                .any(|c| c.path == LINK && c.kind == Kind::Formula)
    }

    pub fn refresh(&mut self) {
        self.copies = places()
            .into_iter()
            .filter_map(|path| {
                let target = std::fs::read_link(&path)
                    .ok()
                    .map(|t| t.to_string_lossy().into_owned());
                if target.is_none() && !paths::exists(&path) {
                    return None;
                }
                let broken = target.as_ref().is_some_and(|t| !paths::exists(t));
                let real = if broken {
                    target.clone().expect("checked")
                } else {
                    paths::canonical(&path)
                };
                let kind = if real.ends_with(".app/Contents/Helpers/broom") {
                    Kind::App
                } else if real.contains("/Cellar/broom/") {
                    Kind::Formula
                } else {
                    Kind::Other
                };
                Some(Copy { path, kind, broken })
            })
            .collect();
    }

    pub fn install(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let Some(bundled) = self.bundled.clone() else {
            return;
        };
        if !self.can_install() {
            return;
        }
        self.run(
            &format!(
                "/bin/mkdir -p /usr/local/bin && /bin/ln -sfn {} {}",
                quote(&bundled),
                LINK
            ),
            &l(
                "Broom 要在 /usr/local/bin 放一个 broom 命令行的链接。",
                "Broom wants to link its broom command line into /usr/local/bin.",
            ),
            cx,
        );
    }

    /// Only the link to an app's broom: a program someone put there by hand stays.
    pub fn remove(&mut self, cx: &mut gpui_kit::Context<Self>) {
        let Some(here) = self.copies.iter().find(|c| c.path == LINK) else {
            return;
        };
        if here.kind != Kind::App {
            return;
        }
        self.run(
            &format!("if [ -L {LINK} ]; then /bin/rm {LINK}; fi"),
            &l(
                "Broom 要删掉 /usr/local/bin 里的 broom 链接。",
                "Broom wants to remove the broom link from /usr/local/bin.",
            ),
            cx,
        );
    }

    /// macOS asks for the password; nothing of Broom runs as root. The script and prompt go in
    /// as arguments, so nothing in them needs AppleScript quoting.
    fn run(&mut self, script: &str, prompt: &str, cx: &mut gpui_kit::Context<Self>) {
        self.is_working = true;
        self.problem = None;
        cx.notify();
        let argv: Vec<String> = [
            "/usr/bin/osascript".into(),
            "-e".into(),
            "on run argv".into(),
            "-e".into(),
            "do shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges".into(),
            "-e".into(),
            "end run".into(),
            script.into(),
            prompt.into(),
        ]
        .into();
        let task = cx.spawn(async move |this, cx| {
            let r = cx
                .background_spawn(
                    async move { shell::run_full(&argv, None, 300.0, &[], &|| false) },
                )
                .await;
            this.update(cx, |t, cx| {
                // -128: they pressed Cancel.
                if !r.ok() && !r.stderr.contains("-128") {
                    t.problem = Some(r.stderr.trim().to_string());
                }
                t.is_working = false;
                t.refresh();
                cx.notify();
            })
            .ok();
        });
        self.task = Some(task);
    }
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
