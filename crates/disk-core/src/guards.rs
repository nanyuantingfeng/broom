//! Hard safety rules that no recognizer can override.

use std::sync::LazyLock;

use crate::fmt::{self, l};
use crate::{
    firmlinks, paths,
    shell::{self, ShellResult},
    sys, volume,
};

fn home() -> &'static str {
    static HOME: LazyLock<String> = LazyLock::new(paths::home_dir);
    &HOME
}

pub static DENIED_PREFIXES: LazyLock<Vec<String>> = LazyLock::new(|| {
    let h = home();
    [
        format!("{h}/Library/Mobile Documents"), // iCloud Drive: deleting here deletes in the cloud
        format!("{h}/Library/CloudStorage"),     // Dropbox, OneDrive, Google Drive, ...
        format!("{h}/Library/Mail"),
        format!("{h}/Library/Messages"),
        format!("{h}/Library/Keychains"),
        format!("{h}/.ssh"),
        format!("{h}/.gnupg"),
        "/System".into(),
        "/usr".into(),
        "/bin".into(),
        "/sbin".into(),
        "/Library".into(), // every user's: apps' system components, fonts, ...
        "/Applications/Utilities".into(),
    ]
    .into_iter()
    .collect()
});

/// Folders that hold many apps' data or many apps: never removed as a whole.
pub static DENIED_FOLDERS: LazyLock<std::collections::HashSet<String>> = LazyLock::new(|| {
    let h = home();
    let mut s: std::collections::HashSet<String> =
        ["/Applications".to_string(), format!("{h}/Applications")]
            .into_iter()
            .collect();
    for f in [
        "Application Support",
        "Caches",
        "Containers",
        "Group Containers",
        "Preferences",
        "Saved Application State",
        "HTTPStorages",
        "WebKit",
        "Logs",
        "Cookies",
        "LaunchAgents",
    ] {
        s.insert(format!("{h}/Library/{f}"));
    }
    s
});

pub const DENIED_SUFFIXES: [&str; 5] = [
    ".photoslibrary",
    ".musiclibrary",
    ".tvlibrary",
    ".imovielibrary",
    ".fcpbundle",
];

static HOME_LIBRARY: LazyLock<String> = LazyLock::new(|| format!("{}/Library", home()));

/// True if the path must never be deleted or trashed by Broom.
pub fn is_denied(path: &str) -> bool {
    let p = firmlinks::user_path(&paths::standardize(path));
    let h = home();
    if p == h
        || p == "/"
        || p == "/Users"
        || p == *HOME_LIBRARY
        || p == "/Volumes"
        || DENIED_FOLDERS.contains(&p)
    {
        return true;
    }
    // A disk's own root folder (`/` and `/System/...` are already denied above).
    if p.starts_with("/Volumes/") && volume::is_volume_root(&p) {
        return true;
    }
    if DENIED_PREFIXES.iter().any(|d| {
        p == *d || (p.starts_with(d.as_str()) && p.as_bytes().get(d.len()) == Some(&b'/'))
    }) {
        return true;
    }
    p.split('/')
        .any(|comp| comp == ".git" || DENIED_SUFFIXES.iter().any(|s| comp.ends_with(s)))
}

/// The git work tree containing `path`, if any.
pub fn git_root_of(path: &str) -> Option<String> {
    let mut cur = paths::deleting_last(path);
    while cur.len() > 1 {
        if paths::exists(&format!("{cur}/.git")) {
            return Some(cur);
        }
        cur = paths::deleting_last(&cur);
    }
    None
}

/// True if git tracks any file at or below `path`. Fails closed: if git can't answer for a
/// folder inside a repo, we assume it tracks something.
pub fn has_tracked_files(path: &str) -> bool {
    let Some(root) = git_root_of(path) else {
        return false;
    };
    let r: ShellResult = shell::run(&[
        "git".into(),
        "-C".into(),
        root,
        "ls-files".into(),
        "--".into(),
        path.into(),
    ]);
    if !r.ok() {
        return true;
    }
    r.stdout.chars().any(|c| !c.is_whitespace())
}

/// A running program, as `ps` shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    pub pid: i32,
    pub command: String,
    /// Whose it is. The person can't stop somebody else's (root's daemon).
    pub uid: u32,
}

impl Program {
    /// The program's file name, like `uv` or `node`.
    pub fn name(&self) -> String {
        self.command
            .split(' ')
            .next()
            .map_or_else(String::new, shell::program_name)
    }

    /// The command line with folders left out, short enough for a message: `mytool serve --stdio`.
    pub fn summary(&self) -> String {
        let s = self
            .command
            .split(' ')
            .map(|w| {
                if w.starts_with('/') {
                    shell::program_name(w)
                } else {
                    w.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        if s.chars().count() > 48 {
            let cut: String = s.chars().take(47).collect();
            format!("{cut}…")
        } else {
            s
        }
    }
}

/// The running programs, or None if they can't be read.
pub fn running_programs() -> Option<Vec<Program>> {
    // `ps` pads its columns, so fields are separated by runs of blanks.
    let r = shell::run_full(
        &[
            "ps".into(),
            "-axww".into(),
            "-o".into(),
            "pid=,uid=,command=".into(),
        ],
        None,
        10.0,
        &[],
        &|| false,
    );
    if !r.ok() {
        return None;
    }
    Some(
        r.stdout
            .lines()
            .filter_map(|line| {
                let mut f = line.trim_start().splitn(2, char::is_whitespace);
                let pid: i32 = f.next()?.parse().ok()?;
                let (uid, command) = f.next()?.trim_start().split_once(char::is_whitespace)?;
                let uid: u32 = uid.parse().ok()?;
                Some(Program {
                    pid,
                    uid,
                    command: command.to_string(),
                })
            })
            .collect(),
    )
}

/// A running program that was started from inside `path` or was handed a path inside it, like
/// an MCP server that npx runs from `~/.npm/_npx`, or ffmpeg reading a frames folder.
pub fn program_using(path: &str, programs: &[Program]) -> Option<Program> {
    let p = firmlinks::user_path(&paths::standardize(path));
    programs
        .iter()
        .find(|g| {
            g.command.contains(&format!("{p}/"))
                || g.command.contains(&format!("{p} "))
                || g.command.ends_with(&p)
        })
        .cloned()
}

/// A running program from the app at `path`, or from a copy of it that macOS runs from somewhere
/// else (App Translocation runs downloaded apps from a hidden folder).
pub fn program_in_app(path: &str, programs: &[Program]) -> Option<Program> {
    programs_in_app(path, programs).first().cloned()
}

/// Every running program from the app at `path`, a copy run from somewhere else included.
pub fn programs_in_app(path: &str, programs: &[Program]) -> Vec<Program> {
    let p = firmlinks::user_path(&paths::standardize(path));
    let inside = format!("/{}/Contents/", paths::last_component(path));
    programs
        .iter()
        .filter(|g| {
            g.command.contains(&format!("{p}/"))
                || g.command.contains(&format!("{p} "))
                || g.command.ends_with(&p)
                || g.command.contains(&inside)
        })
        .cloned()
        .collect()
}

/// The app itself among `programs` (its main program, the one its owner can quit), as against
/// the daemons and helpers it leaves running in the background.
pub fn main_program_of_app(path: &str, programs: &[Program]) -> Option<Program> {
    let file = paths::last_component(path);
    let exe = [
        format!("{path}/Contents/Info.plist"),
        format!("{path}/WrappedBundle/Info.plist"),
    ]
    .iter()
    .find_map(|p| crate::plist_util::string(p, "CFBundleExecutable"))
    .filter(|s| !s.is_empty())
    .unwrap_or_default();
    let tail = format!("/{file}/Contents/MacOS/{exe}");
    programs
        .iter()
        .find(|g| {
            if exe.is_empty() {
                g.command.contains(&tail)
            } else {
                g.command.ends_with(&tail) || g.command.contains(&format!("{tail} "))
            }
        })
        .cloned()
}

/// Something changed this recently is still being worked on: recognizers don't tick it by
/// default. Once ticked, by them or by the person, it is cleaned like anything else.
pub const QUIET_PERIOD: f64 = 7.0 * 86400.0;

/// Newest of mtime / ctime for the item itself (its own inode).
pub fn last_change(path: &str) -> Option<f64> {
    let md = std::fs::symlink_metadata(path).ok()?;
    use std::os::unix::fs::MetadataExt;
    Some(md.mtime().max(md.ctime()) as f64)
}

/// When `path` was last changed, if that is within the quiet period.
pub fn recent_change(path: &str, now: f64) -> Option<f64> {
    let d = last_change(path)?;
    (now - d < QUIET_PERIOD).then_some(d)
}

/// "changed 10-31 18:07": a warning on an item you may still be working on.
pub fn recent_note(changed: f64, now: f64) -> String {
    l(
        &format!("{} 刚改过，确认不再用了再勾", fmt::stamp(changed, now)),
        &format!(
            "changed {}; make sure you are done with it",
            fmt::stamp(changed, now)
        ),
    )
}

/// True when macOS System Integrity Protection guards the file (it can't be moved or deleted).
pub fn is_restricted(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|st| {
        use std::os::darwin::fs::MetadataExt;
        st.st_flags() & sys::SF_RESTRICTED != 0
    })
}

/// Whether a file is a plain regular file (not a symlink, not a directory).
pub fn is_regular_file(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_programs_are_listed() {
        let ps = running_programs().expect("ps works");
        assert!(
            ps.iter().any(|p| p.pid == std::process::id() as i32),
            "this test's own process is running"
        );
    }

    #[test]
    fn program_names_are_short() {
        let p = Program {
            pid: 1,
            uid: 501,
            command: "/usr/local/bin/mytool serve --stdio /a/long/path".into(),
        };
        assert_eq!(p.name(), "mytool");
        assert_eq!(p.summary(), "mytool serve --stdio path");
    }
}
