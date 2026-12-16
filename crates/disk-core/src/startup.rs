//! macOS startup & login items discovery and toggling:
//! - User LaunchAgents (`~/Library/LaunchAgents`)
//! - Global LaunchAgents (`/Library/LaunchAgents`)
//! - System LaunchDaemons (`/Library/LaunchDaemons`)
//! - User Login Items (via `System Events` AppleScript)
//!
//! Matches each item back to its owning `.app` bundle when installed, detects real
//! `launchctl print-disabled` overrides, flags broken executables, and lets the UI
//! toggle items cleanly or reveal the exact `.plist`/`.app` in Finder.

use std::collections::HashMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::fmt::l;
use crate::paths;
use crate::recognizers::app::{App as InstalledApp, AppRecognizer};
use crate::shell;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum StartupKind {
    /// macOS Login Item (app launched at login).
    LoginItem,
    /// `~/Library/LaunchAgents/*.plist`
    UserAgent,
    /// `/Library/LaunchAgents/*.plist`
    GlobalAgent,
    /// `/Library/LaunchDaemons/*.plist`
    SystemDaemon,
}

impl StartupKind {
    pub fn is_login_item(self) -> bool {
        matches!(self, StartupKind::LoginItem)
    }

    pub fn requires_admin(self) -> bool {
        matches!(self, StartupKind::GlobalAgent | StartupKind::SystemDaemon)
    }

    pub fn badge(self) -> String {
        match self {
            StartupKind::LoginItem => l("登录项", "Login Item"),
            StartupKind::UserAgent => l("用户代理", "User Agent"),
            StartupKind::GlobalAgent => l("全局代理", "Global Agent"),
            StartupKind::SystemDaemon => l("系统守护", "System Daemon"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupStatus {
    AllOn,
    Partial,
    AllOff,
}

impl StartupStatus {
    pub fn label(self) -> String {
        match self {
            StartupStatus::AllOn => l("全部开启", "All Enabled"),
            StartupStatus::Partial => l("部分开启", "Partially Enabled"),
            StartupStatus::AllOff => l("全部关闭", "All Disabled"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupItem {
    pub id: String,
    pub label: String,
    pub file_name: String,
    /// Exact `.plist` or `.app` path on disk (used to reveal and select in Finder).
    pub path: String,
    pub kind: StartupKind,
    pub enabled: bool,
    /// True when the referenced executable path no longer exists on disk.
    pub broken: bool,
    pub executable: Option<String>,
    pub app_name: Option<String>,
    pub app_path: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupGroup {
    pub id: String,
    pub title: String,
    pub app_path: Option<String>,
    pub items: Vec<StartupItem>,
}

impl StartupGroup {
    pub fn enabled_count(&self) -> usize {
        self.items.iter().filter(|i| i.enabled).count()
    }

    pub fn broken_count(&self) -> usize {
        self.items.iter().filter(|i| i.broken).count()
    }

    pub fn status(&self) -> StartupStatus {
        let on = self.enabled_count();
        if on == 0 {
            StartupStatus::AllOff
        } else if on == self.items.len() {
            StartupStatus::AllOn
        } else {
            StartupStatus::Partial
        }
    }
}

fn current_uid() -> u32 {
    // SAFETY: POSIX `getuid` has no preconditions.
    unsafe { libc::getuid() }
}

/// Parses `launchctl print-disabled <domain>` output into `label -> is_disabled`.
pub fn parse_launchctl_disabled(output: &str) -> HashMap<String, bool> {
    let mut map = HashMap::new();
    for line in output.lines() {
        let trimmed = line.trim();
        let Some((left, right)) = trimmed.split_once("=>") else {
            continue;
        };
        let label = left.trim().trim_matches('"');
        if label.is_empty() {
            continue;
        }
        let val = right.trim().trim_end_matches(';');
        match val {
            "disabled" | "true" => {
                map.insert(label.to_string(), true);
            }
            "enabled" | "false" => {
                map.insert(label.to_string(), false);
            }
            _ => {}
        }
    }
    map
}

fn read_launchctl_disabled(domain: &str) -> HashMap<String, bool> {
    let r = shell::run_full(
        &[
            "/bin/launchctl".into(),
            "print-disabled".into(),
            domain.into(),
        ],
        None,
        5.0,
        &[],
        &|| false,
    );
    if !r.ok() {
        return HashMap::new();
    }
    parse_launchctl_disabled(&r.stdout)
}

/// Extracts `<...>.app` bundle path when an executable lives inside an app bundle.
fn enclosing_app_bundle(exe: &str) -> Option<String> {
    let idx = exe.find(".app/")?;
    let app_path = &exe[..idx + 4];
    paths::exists(app_path).then(|| app_path.to_string())
}

/// Matches a startup item's executable, associated bundle IDs, or label to an installed app.
fn match_app(
    executable: Option<&str>,
    associated_ids: &[String],
    label: &str,
    installed: &[InstalledApp],
) -> (Option<String>, Option<String>) {
    // 1. Direct executable path inside an `.app` bundle.
    if let Some(exe) = executable
        && let Some(bundle) = enclosing_app_bundle(exe)
    {
        if let Some(app) = installed.iter().find(|a| a.path == bundle) {
            return (Some(app.name.clone()), Some(app.path.clone()));
        }
        let stem = Path::new(&bundle)
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty());
        if let Some(name) = stem {
            return (Some(name), Some(bundle));
        }
    }

    // 2. `AssociatedBundleIdentifiers` exact match.
    for aid in associated_ids {
        if let Some(app) = installed.iter().find(|a| a.id.eq_ignore_ascii_case(aid)) {
            return (Some(app.name.clone()), Some(app.path.clone()));
        }
    }

    // 3. Longest bundle ID prefix match on the launchd label.
    let label_lower = label.to_lowercase();
    let mut best: Option<&InstalledApp> = None;
    for app in installed {
        let id_lower = app.id.to_lowercase();
        if id_lower.is_empty() {
            continue;
        }
        let matches = label_lower == id_lower
            || label_lower
                .strip_prefix(&id_lower)
                .is_some_and(|rest| rest.starts_with('.'));
        if matches && best.is_none_or(|b| app.id.len() > b.id.len()) {
            best = Some(app);
        }
    }
    if let Some(app) = best {
        return (Some(app.name.clone()), Some(app.path.clone()));
    }

    (None, None)
}

/// Inspects a single launchd `.plist` file into a `StartupItem`.
fn parse_launch_plist(
    path: &str,
    kind: StartupKind,
    overrides: &HashMap<String, bool>,
    installed: &[InstalledApp],
) -> Option<StartupItem> {
    let file_name = paths::last_component(path);
    if !file_name.ends_with(".plist") {
        return None;
    }
    // Skip Broom's own privileged helper plist.
    if file_name == crate::privileged::PLIST_NAME {
        return None;
    }

    let val = plist::Value::from_file(path).ok();
    let dict = val.as_ref().and_then(|v| v.as_dictionary());

    let fallback_label = file_name.trim_end_matches(".plist").to_string();
    let label = dict
        .and_then(|d| d.get("Label"))
        .and_then(|v| v.as_string())
        .map(String::from)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback_label);

    let executable = dict.and_then(|d| {
        d.get("Program")
            .and_then(|v| v.as_string())
            .map(String::from)
            .or_else(|| {
                d.get("ProgramArguments")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.first())
                    .and_then(|v| v.as_string())
                    .map(String::from)
            })
    });

    let associated_ids: Vec<String> = dict
        .and_then(|d| d.get("AssociatedBundleIdentifiers"))
        .map(|v| match v {
            plist::Value::String(s) => vec![s.clone()],
            plist::Value::Array(arr) => arr
                .iter()
                .filter_map(|x| x.as_string().map(String::from))
                .collect(),
            _ => Vec::new(),
        })
        .unwrap_or_default();

    let plist_disabled = dict
        .and_then(|d| d.get("Disabled"))
        .and_then(|v| v.as_boolean())
        .unwrap_or(false);

    let is_disabled = overrides.get(&label).copied().unwrap_or(plist_disabled);
    let broken = executable
        .as_deref()
        .is_some_and(|exe| exe.starts_with('/') && !paths::exists(exe));

    let (app_name, app_path) = match_app(executable.as_deref(), &associated_ids, &label, installed);

    Some(StartupItem {
        id: path.to_string(),
        label,
        file_name: file_name.to_string(),
        path: path.to_string(),
        kind,
        enabled: !is_disabled,
        broken,
        executable,
        app_name,
        app_path,
    })
}

fn scan_plist_dir(
    dir: &str,
    kind: StartupKind,
    overrides: &HashMap<String, bool>,
    installed: &[InstalledApp],
) -> Vec<StartupItem> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        let Some(ps) = p.to_str() else { continue };
        if let Some(item) = parse_launch_plist(ps, kind, overrides, installed) {
            out.push(item);
        }
    }
    out
}

/// Queries macOS user login items via `System Events`. Fails gracefully without hanging
/// if Automation permission is unavailable.
fn scan_login_items(installed: &[InstalledApp]) -> Vec<StartupItem> {
    let script = r#"
tell application "System Events"
    set out to ""
    repeat with li in login items
        set n to name of li
        set p to ""
        try
            set p to path of li
        end try
        set out to out & n & tab & p & linefeed
    end repeat
    return out
end tell
"#;
    let r = shell::run_full(
        &["/usr/bin/osascript".into(), "-e".into(), script.into()],
        None,
        3.0,
        &[],
        &|| false,
    );
    if !r.ok() {
        return Vec::new();
    }

    let mut out = Vec::new();
    for line in r.stdout.lines() {
        let Some((name, raw_path)) = line.split_once('\t') else {
            continue;
        };
        let name = name.trim();
        let raw_path = raw_path.trim();
        if name.is_empty() {
            continue;
        }
        let path = if !raw_path.is_empty() {
            raw_path.to_string()
        } else {
            installed
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(name))
                .map(|a| a.path.clone())
                .unwrap_or_default()
        };
        if path.is_empty() {
            continue;
        }
        let file_name = paths::last_component(&path);
        let broken = !paths::exists(&path);
        let app_match = installed.iter().find(|a| a.path == path);
        let app_name = app_match
            .map(|a| a.name.clone())
            .unwrap_or_else(|| name.to_string());

        out.push(StartupItem {
            id: format!("login:{path}"),
            label: name.to_string(),
            file_name: file_name.to_string(),
            path: path.clone(),
            kind: StartupKind::LoginItem,
            enabled: true,
            broken,
            executable: Some(path.clone()),
            app_name: Some(app_name),
            app_path: path.ends_with(".app").then_some(path),
        });
    }
    out
}

/// Scans all user/global LaunchAgents, System LaunchDaemons, and Login Items, grouped by app.
pub fn scan() -> Vec<StartupGroup> {
    let home = paths::home_dir();
    let installed =
        AppRecognizer::installed(&["/Applications".into(), format!("{home}/Applications")]);

    let uid = current_uid();
    let gui_overrides = read_launchctl_disabled(&format!("gui/{uid}"));
    let sys_overrides = read_launchctl_disabled("system");

    let mut items = Vec::new();
    items.extend(scan_login_items(&installed));
    items.extend(scan_plist_dir(
        &format!("{home}/Library/LaunchAgents"),
        StartupKind::UserAgent,
        &gui_overrides,
        &installed,
    ));
    items.extend(scan_plist_dir(
        "/Library/LaunchAgents",
        StartupKind::GlobalAgent,
        &gui_overrides,
        &installed,
    ));
    items.extend(scan_plist_dir(
        "/Library/LaunchDaemons",
        StartupKind::SystemDaemon,
        &sys_overrides,
        &installed,
    ));

    group_items(items)
}

/// Returns broken user LaunchAgents (`~/Library/LaunchAgents/*.plist` whose executable is gone).
/// Used by System Scan to surface safe-to-trash orphaned startup plists.
pub fn broken_user_agents() -> Vec<StartupItem> {
    let home = paths::home_dir();
    let installed =
        AppRecognizer::installed(&["/Applications".into(), format!("{home}/Applications")]);
    broken_user_agents_with(&installed)
}

/// Same as `broken_user_agents`, reusing an already-enumerated installed app list.
pub fn broken_user_agents_with(installed: &[crate::recognizers::app::App]) -> Vec<StartupItem> {
    let home = paths::home_dir();
    let uid = current_uid();
    let gui_overrides = read_launchctl_disabled(&format!("gui/{uid}"));
    scan_plist_dir(
        &format!("{home}/Library/LaunchAgents"),
        StartupKind::UserAgent,
        &gui_overrides,
        installed,
    )
    .into_iter()
    .filter(|i| i.broken)
    .collect()
}

pub fn group_items(items: Vec<StartupItem>) -> Vec<StartupGroup> {
    let mut by_key: HashMap<String, StartupGroup> = HashMap::new();
    for item in items {
        let (key, title, app_path) = match (&item.app_name, &item.app_path) {
            (Some(name), path) => (
                path.clone().unwrap_or_else(|| format!("app:{name}")),
                name.clone(),
                path.clone(),
            ),
            (None, _) => ("unknown".to_string(), l("未知应用", "Unknown App"), None),
        };
        by_key
            .entry(key.clone())
            .or_insert_with(|| StartupGroup {
                id: key,
                title,
                app_path,
                items: Vec::new(),
            })
            .items
            .push(item);
    }

    let mut groups: Vec<StartupGroup> = by_key.into_values().collect();
    for g in &mut groups {
        g.items.sort_by(|a, b| {
            b.kind
                .is_login_item()
                .cmp(&a.kind.is_login_item())
                .then_with(|| a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()))
        });
    }
    groups.sort_by(|a, b| {
        let a_unknown = a.id == "unknown";
        let b_unknown = b.id == "unknown";
        b_unknown
            .cmp(&a_unknown)
            .then_with(|| b.enabled_count().cmp(&a.enabled_count()))
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    groups
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn as_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Enables or disables a single startup item without deleting its configuration file.
pub fn set_enabled(item: &StartupItem, on: bool) -> Result<(), String> {
    match item.kind {
        StartupKind::UserAgent => {
            let domain = format!("gui/{}", current_uid());
            let target = format!("{domain}/{}", item.label);
            let cmd = if on { "enable" } else { "disable" };
            let r = shell::run_full(
                &["/bin/launchctl".into(), cmd.into(), target],
                None,
                10.0,
                &[],
                &|| false,
            );
            if !r.ok() {
                let err = r.stderr.trim();
                return Err(if err.is_empty() {
                    l("launchctl 切换失败", "launchctl failed to update agent")
                } else {
                    err.to_string()
                });
            }
            // Best-effort live bootstrap / bootout so change takes effect right away.
            let sub = if on { "bootstrap" } else { "bootout" };
            let _ = shell::run_full(
                &[
                    "/bin/launchctl".into(),
                    sub.into(),
                    domain,
                    item.path.clone(),
                ],
                None,
                10.0,
                &[],
                &|| false,
            );
            Ok(())
        }
        StartupKind::GlobalAgent | StartupKind::SystemDaemon => {
            let domain = if item.kind == StartupKind::GlobalAgent {
                format!("gui/{}", current_uid())
            } else {
                "system".to_string()
            };
            let target = format!("{domain}/{}", item.label);
            let cmd = if on { "enable" } else { "disable" };
            let sub = if on { "bootstrap" } else { "bootout" };
            let script = format!(
                "/bin/launchctl {cmd} {} && (/bin/launchctl {sub} {} {} || true)",
                sh_quote(&target),
                sh_quote(&domain),
                sh_quote(&item.path)
            );
            let prompt = if on {
                l(
                    &format!("Broom 需要管理员权限以开启启动项「{}」。", item.file_name),
                    &format!(
                        "Broom needs administrator permission to enable “{}”.",
                        item.file_name
                    ),
                )
            } else {
                l(
                    &format!("Broom 需要管理员权限以关闭启动项「{}」。", item.file_name),
                    &format!(
                        "Broom needs administrator permission to disable “{}”.",
                        item.file_name
                    ),
                )
            };
            let argv: Vec<String> = vec![
                "/usr/bin/osascript".into(),
                "-e".into(),
                "on run argv".into(),
                "-e".into(),
                "do shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges".into(),
                "-e".into(),
                "end run".into(),
                script,
                prompt,
            ];
            let r = shell::run_full(&argv, None, 120.0, &[], &|| false);
            if r.ok() {
                Ok(())
            } else if r.stderr.contains("-128") {
                Err(l("已取消授权", "Authorization cancelled"))
            } else {
                Err(r.stderr.trim().to_string())
            }
        }
        StartupKind::LoginItem => {
            let script = if on {
                format!(
                    "tell application \"System Events\" to make login item at end with properties {{path:\"{}\", hidden:false}}",
                    as_escape(&item.path)
                )
            } else {
                format!(
                    "tell application \"System Events\" to delete login item \"{}\"",
                    as_escape(&item.label)
                )
            };
            let r = shell::run_full(
                &["/usr/bin/osascript".into(), "-e".into(), script],
                None,
                15.0,
                &[],
                &|| false,
            );
            if r.ok() {
                Ok(())
            } else {
                Err(r.stderr.trim().to_string())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_launchctl_disabled_output() {
        let sample = r#"
disabled services = {
    "com.example.off" => disabled
    "com.example.on" => enabled
    "com.legacy.off" => true
    "com.legacy.on" => false
}
"#;
        let map = parse_launchctl_disabled(sample);
        assert_eq!(map.get("com.example.off"), Some(&true));
        assert_eq!(map.get("com.example.on"), Some(&false));
        assert_eq!(map.get("com.legacy.off"), Some(&true));
        assert_eq!(map.get("com.legacy.on"), Some(&false));
    }

    #[test]
    fn parses_plist_and_detects_broken_executable() {
        let dir = std::env::temp_dir().join(format!("broom-startup-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let plist_path = dir.join("com.test.ghost.plist");
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.test.ghost</string>
    <key>ProgramArguments</key>
    <array>
        <string>/nonexistent/path/to/ghost-helper</string>
    </array>
</dict>
</plist>"#;
        std::fs::write(&plist_path, xml).expect("write plist");

        let mut overrides = HashMap::new();
        overrides.insert("com.test.ghost".to_string(), true);

        let item = parse_launch_plist(
            plist_path.to_str().expect("utf8"),
            StartupKind::UserAgent,
            &overrides,
            &[],
        )
        .expect("parsed item");
        assert_eq!(item.label, "com.test.ghost");
        assert!(!item.enabled);
        assert!(item.broken);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn groups_items_by_app_and_unknown() {
        let items = vec![
            StartupItem {
                id: "1".into(),
                label: "com.a.agent".into(),
                file_name: "com.a.agent.plist".into(),
                path: "/tmp/com.a.agent.plist".into(),
                kind: StartupKind::UserAgent,
                enabled: true,
                broken: false,
                executable: None,
                app_name: None,
                app_path: None,
            },
            StartupItem {
                id: "2".into(),
                label: "Alfred 5".into(),
                file_name: "Alfred 5.app".into(),
                path: "/Applications/Alfred 5.app".into(),
                kind: StartupKind::LoginItem,
                enabled: true,
                broken: false,
                executable: Some("/Applications/Alfred 5.app".into()),
                app_name: Some("Alfred 5".into()),
                app_path: Some("/Applications/Alfred 5.app".into()),
            },
        ];
        let groups = group_items(items);
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().any(|g| g.title == "Alfred 5"));
        assert!(groups.iter().any(|g| g.id == "unknown"));
    }
}
