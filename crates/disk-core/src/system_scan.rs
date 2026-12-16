//! Structured system junk scanner covering:
//! - System Junk: system caches, system & diagnostic logs, broken startup agents, iOS update/photo
//!   caches, iOS device backups, Trash, and Downloads.
//! - App Junk: per-app caches & runtime logs (Xcode, WeChat, terminals, Electron apps, etc.),
//!   other apps' caches & logs, and unused `.dmg`/`.pkg` installers.
//! - Internet Junk: Mail cache, Safari cache, Chromium/Firefox browser caches, and macOS download
//!   quarantine logs.
//!
//! Every emitted item is a standard `ReclaimItem` guarded by `guards::is_denied` and cleaned
//! through Broom's regular `Executor` + safety checks + SQLite journal.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::fmt::{self, l};
use crate::foreign_db;
use crate::guards;
use crate::model::{ReclaimAction, ReclaimItem, Tier};
use crate::paths;
use crate::privacy;
use crate::recognizers::app::{App as InstalledApp, AppRecognizer};
use crate::startup;
use crate::tree::ScanTree;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SystemCategoryKind {
    SystemJunk,
    AppJunk,
    InternetJunk,
}

impl SystemCategoryKind {
    pub const ALL: [SystemCategoryKind; 3] = [
        SystemCategoryKind::SystemJunk,
        SystemCategoryKind::AppJunk,
        SystemCategoryKind::InternetJunk,
    ];

    pub fn title(self) -> String {
        match self {
            SystemCategoryKind::SystemJunk => l("系统垃圾", "System Junk"),
            SystemCategoryKind::AppJunk => l("应用垃圾", "App Junk"),
            SystemCategoryKind::InternetJunk => l("上网垃圾", "Internet Junk"),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemJunkGroup {
    pub id: String,
    pub title: String,
    pub description: String,
    pub app_path: Option<String>,
    pub items: Vec<ReclaimItem>,
}

impl SystemJunkGroup {
    pub fn total_bytes(&self) -> u64 {
        self.items.iter().map(|i| i.estimate).sum()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemCategory {
    pub kind: SystemCategoryKind,
    pub groups: Vec<SystemJunkGroup>,
}

impl SystemCategory {
    pub fn total_bytes(&self) -> u64 {
        self.groups.iter().map(SystemJunkGroup::total_bytes).sum()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemScanReport {
    pub created_at: f64,
    pub categories: Vec<SystemCategory>,
}

impl SystemScanReport {
    pub fn total_bytes(&self) -> u64 {
        self.categories
            .iter()
            .map(SystemCategory::total_bytes)
            .sum()
    }

    pub fn all_items(&self) -> Vec<ReclaimItem> {
        self.categories
            .iter()
            .flat_map(|c| c.groups.iter())
            .flat_map(|g| g.items.iter().cloned())
            .collect()
    }

    pub fn preselected_ids(&self) -> HashSet<String> {
        self.categories
            .iter()
            .flat_map(|c| c.groups.iter())
            .flat_map(|g| g.items.iter())
            .filter(|i| i.preselected && i.tier < Tier::Guide)
            .map(|i| i.id.clone())
            .collect()
    }
}

/// Fast size lookup: uses `ScanTree` when available, otherwise walks the path directly
/// (bounded depth so huge directories stay snappy).
fn measure_path(path: &str, tree: Option<&ScanTree>) -> u64 {
    if let Some(t) = tree
        && let Some(node) = t.find(path)
    {
        return t.size(node);
    }
    walk_size(Path::new(path), 0)
}

fn walk_size(p: &Path, depth: usize) -> u64 {
    let Ok(md) = std::fs::symlink_metadata(p) else {
        return 0;
    };
    if md.file_type().is_symlink() {
        return 0;
    }
    if md.is_file() {
        return md.blocks().saturating_mul(512).max(md.len());
    }
    if !md.is_dir() || depth > 8 {
        return 0;
    }
    let Ok(entries) = std::fs::read_dir(p) else {
        return 0;
    };
    let mut sum: u64 = 0;
    for entry in entries.flatten() {
        sum = sum.saturating_add(walk_size(&entry.path(), depth + 1));
    }
    sum
}

/// Lists direct child paths inside `dir`, excluding symlinks and `.DS_Store`.
fn direct_children(dir: &str, off_limits: &[String]) -> Vec<String> {
    if privacy::is_inside(dir, off_limits) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".DS_Store" || name_str == ".localized" {
            continue;
        }
        let p = entry.path();
        if std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
            continue;
        }
        if let Some(ps) = p.to_str() {
            let clean = ps.to_string();
            if !guards::is_denied(&clean) && !privacy::is_inside(&clean, off_limits) {
                out.push(clean);
            }
        }
    }
    out
}

fn delete_item(
    id_prefix: &str,
    path: String,
    label: impl Into<String>,
    bytes: u64,
    reason: String,
    preselected: bool,
) -> Option<ReclaimItem> {
    if bytes == 0 || guards::is_denied(&path) {
        return None;
    }
    Some(ReclaimItem::new(
        format!("sys:{id_prefix}:{path}"),
        label.into(),
        Some(path.clone()),
        bytes,
        None,
        Tier::Regenerable,
        ReclaimAction::Delete { path },
        Some(l("下次运行时自动重建", "rebuilt automatically when needed")),
        reason,
        preselected,
    ))
}

fn trash_item(
    id_prefix: &str,
    path: String,
    label: impl Into<String>,
    bytes: u64,
    reason: String,
    preselected: bool,
) -> Option<ReclaimItem> {
    if guards::is_denied(&path) {
        return None;
    }
    Some(ReclaimItem::new(
        format!("sys:{id_prefix}:{path}"),
        label.into(),
        Some(path.clone()),
        bytes,
        None,
        Tier::Yours,
        ReclaimAction::Trash { path },
        Some(l("可从废纸篓放回原处", "recoverable from the Trash")),
        reason,
        preselected,
    ))
}

/// Scans all three structured system junk categories (System Junk, App Junk, Internet Junk).
pub fn scan(tree: Option<&ScanTree>) -> SystemScanReport {
    let home = paths::home_dir();
    let off_limits: Vec<String> = privacy::roots_to_skip()
        .into_iter()
        .map(|s| crate::firmlinks::user_path(&s))
        .collect();
    let installed =
        AppRecognizer::installed(&["/Applications".into(), format!("{home}/Applications")]);
    let running = guards::running_programs().unwrap_or_default();
    // Cache `main_program_of_app` per bundle path so Info.plist is read at most once per app.
    let mut app_open_cache: HashMap<String, bool> = HashMap::new();
    let mut is_app_open = |app_path: &str| -> bool {
        if let Some(&open) = app_open_cache.get(app_path) {
            return open;
        }
        let open = guards::main_program_of_app(app_path, &running).is_some();
        app_open_cache.insert(app_path.to_string(), open);
        open
    };

    let mut claimed: HashSet<String> = HashSet::new();

    // -------------------------------------------------------------------------
    // 1. Internet Junk (Mail cache, Safari, Chrome & other browsers, Download logs)
    // -------------------------------------------------------------------------
    let mut internet_groups: Vec<SystemJunkGroup> = Vec::new();

    // Mail cache (never touches ~/Library/Mail itself).
    {
        let mut items = Vec::new();
        let mail_cache = format!("{home}/Library/Caches/com.apple.mail");
        if paths::exists(&mail_cache) && !privacy::is_inside(&mail_cache, &off_limits) {
            let b = measure_path(&mail_cache, tree);
            if let Some(it) = delete_item(
                "mail-cache",
                mail_cache.clone(),
                "com.apple.mail",
                b,
                l("邮件附件与界面缓存", "Mail attachment and UI cache"),
                true,
            ) {
                claimed.insert(mail_cache);
                items.push(it);
            }
        }
        let mail_container =
            format!("{home}/Library/Containers/com.apple.mail/Data/Library/Caches");
        for child in direct_children(&mail_container, &off_limits) {
            let b = measure_path(&child, tree);
            if b < 64_000 {
                continue;
            }
            if let Some(it) = delete_item(
                "mail-ccache",
                child.clone(),
                paths::last_component(&child),
                b,
                l("Mail 容器缓存", "Mail container cache"),
                true,
            ) {
                claimed.insert(child);
                items.push(it);
            }
        }
        if !items.is_empty() {
            items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
            internet_groups.push(SystemJunkGroup {
                id: "inet:mail".into(),
                title: l("Mail 缓存", "Mail Cache"),
                description: l(
                    "收发邮件会下载大量的附件，可以将不会用到的缓存移除",
                    "Cached mail attachments and temporary previews that can be safely removed",
                ),
                app_path: paths::exists("/System/Applications/Mail.app")
                    .then(|| "/System/Applications/Mail.app".to_string()),
                items,
            });
        }
    }

    // Safari cache.
    {
        let mut items = Vec::new();
        let safari_cache = format!("{home}/Library/Caches/com.apple.Safari");
        if paths::exists(&safari_cache) && !privacy::is_inside(&safari_cache, &off_limits) {
            let b = measure_path(&safari_cache, tree);
            if let Some(it) = delete_item(
                "safari-cache",
                safari_cache.clone(),
                "com.apple.Safari",
                b,
                l("Safari 网页缓存", "Safari web cache"),
                true,
            ) {
                claimed.insert(safari_cache);
                items.push(it);
            }
        }
        let safari_container =
            format!("{home}/Library/Containers/com.apple.Safari/Data/Library/Caches");
        for child in direct_children(&safari_container, &off_limits) {
            let b = measure_path(&child, tree);
            if b < 64_000 {
                continue;
            }
            if let Some(it) = delete_item(
                "safari-ccache",
                child.clone(),
                paths::last_component(&child),
                b,
                l("Safari 容器缓存", "Safari container cache"),
                true,
            ) {
                claimed.insert(child);
                items.push(it);
            }
        }
        if !items.is_empty() {
            items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
            internet_groups.push(SystemJunkGroup {
                id: "inet:safari".into(),
                title: "Safari".into(),
                description: l(
                    "Safari 加载页面时缓存的一些网页或资源",
                    "Web pages, scripts and media cached by Safari",
                ),
                app_path: paths::exists("/Applications/Safari.app")
                    .then(|| "/Applications/Safari.app".to_string()),
                items,
            });
        }
    }

    // Third-party browsers caches.
    let browser_defs: &[(&str, &str, &[&str], &str)] = &[
        (
            "chrome",
            "Chrome",
            &[
                "Google/Chrome",
                "Google/Chrome Beta",
                "Google/Chrome Canary",
            ],
            "/Applications/Google Chrome.app",
        ),
        (
            "edge",
            "Microsoft Edge",
            &["Microsoft Edge"],
            "/Applications/Microsoft Edge.app",
        ),
        (
            "brave",
            "Brave",
            &["BraveSoftware"],
            "/Applications/Brave Browser.app",
        ),
        (
            "arc",
            "Arc",
            &["company.thebrowser.Browser"],
            "/Applications/Arc.app",
        ),
        (
            "firefox",
            "Firefox",
            &["Firefox"],
            "/Applications/Firefox.app",
        ),
        (
            "vivaldi",
            "Vivaldi",
            &["Vivaldi"],
            "/Applications/Vivaldi.app",
        ),
        (
            "opera",
            "Opera",
            &["com.operasoftware.Opera"],
            "/Applications/Opera.app",
        ),
    ];
    for &(slug, title, rels, default_app) in browser_defs {
        let app_path = paths::exists(default_app).then(|| default_app.to_string());
        let is_open = app_path.as_deref().is_some_and(&mut is_app_open);
        let mut items = Vec::new();
        for rel in rels.iter() {
            let p = format!("{home}/Library/Caches/{rel}");
            if !paths::exists(&p) || privacy::is_inside(&p, &off_limits) {
                continue;
            }
            let b = measure_path(&p, tree);
            if b < 128_000 {
                continue;
            }
            if let Some(mut it) = delete_item(
                &format!("browser-{slug}"),
                p.clone(),
                rel.to_string(),
                b,
                l(
                    &format!("{title} 加载页面时缓存的网页或资源"),
                    &format!("Web resources cached by {title}"),
                ),
                !is_open,
            ) {
                if is_open {
                    it.warnings.push(l(
                        &format!("{title} 正在运行，退出后即可清理"),
                        &format!("{title} is running; quit it before cleaning"),
                    ));
                }
                claimed.insert(p.clone());
                // Also claim top-level parent like `Google` only if single child, not whole vendor folder.
                items.push(it);
            }
        }
        if !items.is_empty() {
            items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
            internet_groups.push(SystemJunkGroup {
                id: format!("inet:{slug}"),
                title: title.into(),
                description: l(
                    &format!("{title} 加载页面时缓存的一些网页或资源"),
                    &format!("Cached web pages and media stored by {title}"),
                ),
                app_path,
                items,
            });
        }
    }

    // Download quarantine log (macOS QuarantineEventsV2).
    {
        let qdb = format!("{home}/Library/Preferences/com.apple.LaunchServices.QuarantineEventsV2");
        if paths::exists(&qdb) && !privacy::is_inside(&qdb, &off_limits) {
            let count = foreign_db::count(&qdb, "LSQuarantineEvent", None).unwrap_or(0);
            if count > 0 {
                let mut item = ReclaimItem::new(
                    format!("sys:quarantine:{qdb}"),
                    l("下载来源日志", "Download Quarantine Log"),
                    Some(qdb.clone()),
                    measure_path(&qdb, tree),
                    Some(0),
                    Tier::Erase,
                    ReclaimAction::Erase {
                        db: qdb,
                        sql: vec!["DELETE FROM LSQuarantineEvent".into()],
                    },
                    None,
                    l(
                        "记录从浏览器或外部来源下载应用程序和文件的历史日志",
                        "macOS LaunchServices record of downloaded files and apps",
                    ),
                    false,
                );
                item.records = Some(count as usize);
                internet_groups.push(SystemJunkGroup {
                    id: "inet:download-log".into(),
                    title: l("下载日志", "Download Logs"),
                    description: l(
                        "不可信来源下载应用程序的日志记录",
                        "LaunchServices quarantine history of downloaded files",
                    ),
                    app_path: None,
                    items: vec![item],
                });
            }
        }
    }

    // -------------------------------------------------------------------------
    // 2. App Junk (Xcode, named apps' caches & runtime logs, Other Apps, Installers)
    // -------------------------------------------------------------------------
    let mut app_groups: Vec<SystemJunkGroup> = Vec::new();

    // 2a. Xcode development junk (DerivedData, Simulator logs, Xcode caches).
    {
        let mut items = Vec::new();
        for (tag, dir, desc) in [
            (
                "xcode-dd",
                format!("{home}/Library/Developer/Xcode/DerivedData"),
                l("Xcode 构建中间产物", "Xcode DerivedData build cache"),
            ),
            (
                "xcode-simlog",
                format!("{home}/Library/Logs/CoreSimulator"),
                l("iOS 模拟器运行日志", "iOS Simulator runtime logs"),
            ),
            (
                "xcode-devlog",
                format!("{home}/Library/Developer/Xcode/iOS Device Logs"),
                l("iOS 设备调试日志", "iOS device crash & debug logs"),
            ),
        ] {
            for child in direct_children(&dir, &off_limits) {
                let b = measure_path(&child, tree);
                if b < 128_000 {
                    continue;
                }
                if let Some(it) = delete_item(
                    tag,
                    child.clone(),
                    paths::last_component(&child),
                    b,
                    desc.clone(),
                    true,
                ) {
                    claimed.insert(child);
                    items.push(it);
                }
            }
        }
        let xcode_cache = format!("{home}/Library/Caches/com.apple.dt.Xcode");
        if paths::exists(&xcode_cache) && !claimed.contains(&xcode_cache) {
            let b = measure_path(&xcode_cache, tree);
            if b >= 128_000
                && let Some(it) = delete_item(
                    "xcode-cache",
                    xcode_cache.clone(),
                    "com.apple.dt.Xcode",
                    b,
                    l("Xcode 应用缓存", "Xcode app cache"),
                    true,
                )
            {
                claimed.insert(xcode_cache);
                items.push(it);
            }
        }
        if !items.is_empty() {
            items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
            app_groups.push(SystemJunkGroup {
                id: "appjunk:xcode".into(),
                title: l("Xcode 开发垃圾", "Xcode Dev Junk"),
                description: l(
                    "默认清理 Xcode 缓存、构建中间产物及模拟器日志，展开查看具体可清理项",
                    "Xcode DerivedData, app caches, and Simulator/device runtime logs",
                ),
                app_path: paths::exists("/Applications/Xcode.app")
                    .then(|| "/Applications/Xcode.app".to_string()),
                items,
            });
        }
    }

    // 2b. Per-app caches & runtime logs across ~/Library/Caches, ~/Library/Logs,
    //     ~/Library/Containers/*/Data/Library/{Caches,Logs}, and
    //     ~/Library/Application Support/*/{Cache,Code Cache,GPUCache,DawnCache,logs,Logs,Crashpad}.
    let mut by_app: HashMap<String, (String, Option<String>, Vec<ReclaimItem>)> = HashMap::new();
    let mut other_app_items: Vec<ReclaimItem> = Vec::new();
    let mut system_cache_items: Vec<ReclaimItem> = Vec::new();
    let mut system_log_items: Vec<ReclaimItem> = Vec::new();

    // Pre-index installed apps by lowercase bundle ID and name to avoid O(dirs * apps) allocations.
    let mut by_id_lower: HashMap<String, &InstalledApp> = HashMap::with_capacity(installed.len());
    let mut by_name_lower: HashMap<String, &InstalledApp> = HashMap::with_capacity(installed.len());
    for app in &installed {
        if !app.id.is_empty() {
            by_id_lower.entry(app.id.to_lowercase()).or_insert(app);
        }
        if !app.name.is_empty() {
            by_name_lower.entry(app.name.to_lowercase()).or_insert(app);
        }
    }
    let match_installed = |folder_name: &str| -> Option<&InstalledApp> {
        let lower = folder_name.to_lowercase();
        // 1. Exact or dot-delimited prefix bundle ID match (longest prefix wins).
        let mut prefix = lower.as_str();
        loop {
            if let Some(&app) = by_id_lower.get(prefix) {
                return Some(app);
            }
            match prefix.rfind('.') {
                Some(dot) => prefix = &prefix[..dot],
                None => break,
            }
        }
        // 2. Exact app name match (case-insensitive).
        by_name_lower.get(&lower).copied()
    };

    // Scan ~/Library/Caches/*
    let caches_dir = format!("{home}/Library/Caches");
    for child in direct_children(&caches_dir, &off_limits) {
        if claimed.contains(&child) {
            continue;
        }
        let name = paths::last_component(&child);
        // Skip browser vendor folders whose specific sub-browsers we already claimed.
        if matches!(name, "Google" | "BraveSoftware" | "Microsoft Edge")
            && claimed
                .iter()
                .any(|c| c.starts_with(&child) && c.as_bytes().get(child.len()) == Some(&b'/'))
        {
            continue;
        }
        let b = measure_path(&child, tree);
        if b < 256_000 {
            continue;
        }
        if let Some(app) = match_installed(name) {
            let is_open = is_app_open(&app.path);
            if let Some(mut it) = delete_item(
                "app-cache",
                child.clone(),
                format!("{} · {name}", l("缓存", "Cache")),
                b,
                l("应用缓存文件", "Application cache"),
                !is_open,
            ) {
                it.app = Some(app.path.clone());
                claimed.insert(child);
                by_app
                    .entry(app.path.clone())
                    .or_insert_with(|| (app.name.clone(), Some(app.path.clone()), Vec::new()))
                    .2
                    .push(it);
            }
        } else if name.starts_with("com.apple.") || name.starts_with("CloudKit") {
            if let Some(it) = delete_item(
                "sys-cache",
                child.clone(),
                name,
                b,
                l("系统应用产生的缓存", "System app cache"),
                true,
            ) {
                claimed.insert(child);
                system_cache_items.push(it);
            }
        } else if let Some(it) = delete_item(
            "other-cache",
            child.clone(),
            format!("{} · {name}", l("缓存", "Cache")),
            b,
            l("应用缓存文件", "Application cache"),
            true,
        ) {
            claimed.insert(child);
            other_app_items.push(it);
        }
    }

    // Scan ~/Library/Logs/* (both app runtime logs and system/diagnostic reports)
    let logs_dir = format!("{home}/Library/Logs");
    for child in direct_children(&logs_dir, &off_limits) {
        if claimed.contains(&child) {
            continue;
        }
        let name = paths::last_component(&child);
        if name == "CoreSimulator" {
            continue;
        }
        if name == "DiagnosticReports" {
            for report in direct_children(&child, &off_limits) {
                let b = measure_path(&report, tree);
                if b == 0 {
                    continue;
                }
                if let Some(it) = delete_item(
                    "sys-diag",
                    report.clone(),
                    format!("DiagnosticReports/{}", paths::last_component(&report)),
                    b,
                    l("系统崩溃与诊断日志", "System diagnostic & crash report"),
                    true,
                ) {
                    claimed.insert(report);
                    system_log_items.push(it);
                }
            }
            continue;
        }
        let b = measure_path(&child, tree);
        if b < 16_000 {
            continue;
        }
        if let Some(app) = match_installed(name) {
            if let Some(mut it) = delete_item(
                "app-log",
                child.clone(),
                format!("{} · {name}", l("运行日志", "Run Log")),
                b,
                l("应用运行日志文件", "Application runtime logs"),
                true,
            ) {
                it.app = Some(app.path.clone());
                claimed.insert(child);
                by_app
                    .entry(app.path.clone())
                    .or_insert_with(|| (app.name.clone(), Some(app.path.clone()), Vec::new()))
                    .2
                    .push(it);
            }
        } else if name.starts_with("com.apple.")
            || name.ends_with(".log")
            || name.ends_with(".ips")
            || name.ends_with(".diag")
        {
            if let Some(it) = delete_item(
                "sys-log",
                child.clone(),
                name,
                b,
                l("系统运行日志或报告", "System runtime log"),
                true,
            ) {
                claimed.insert(child);
                system_log_items.push(it);
            }
        } else if let Some(it) = delete_item(
            "other-log",
            child.clone(),
            format!("{} · {name}", l("运行日志", "Run Log")),
            b,
            l("应用运行日志文件", "Application runtime logs"),
            true,
        ) {
            claimed.insert(child);
            other_app_items.push(it);
        }
    }

    // Scan ~/Library/Containers/*/Data/Library/{Caches,Logs} (sandboxed apps like WeChat!)
    let containers_dir = format!("{home}/Library/Containers");
    for container in direct_children(&containers_dir, &off_limits) {
        let cid = paths::last_component(&container);
        if cid == "com.apple.mail" || cid == "com.apple.Safari" {
            continue;
        }
        let matched = match_installed(cid);
        for (sub, kind_label, tag, reason) in [
            (
                "Data/Library/Caches",
                l("容器缓存", "Container Cache"),
                "ctr-cache",
                l("沙盒应用缓存文件", "Sandboxed app cache"),
            ),
            (
                "Data/Library/Logs",
                l("运行日志", "Run Log"),
                "ctr-log",
                l("沙盒应用运行日志", "Sandboxed app runtime logs"),
            ),
        ] {
            let sub_dir = format!("{container}/{sub}");
            for child in direct_children(&sub_dir, &off_limits) {
                if claimed.contains(&child) {
                    continue;
                }
                let b = measure_path(&child, tree);
                if b < 256_000 {
                    continue;
                }
                let cname = paths::last_component(&child);
                if let Some(app) = matched {
                    let is_open = is_app_open(&app.path);
                    if let Some(mut it) = delete_item(
                        tag,
                        child.clone(),
                        format!("{kind_label} · {cname}"),
                        b,
                        reason.clone(),
                        !is_open,
                    ) {
                        it.app = Some(app.path.clone());
                        claimed.insert(child);
                        by_app
                            .entry(app.path.clone())
                            .or_insert_with(|| {
                                (app.name.clone(), Some(app.path.clone()), Vec::new())
                            })
                            .2
                            .push(it);
                    }
                } else if cid.starts_with("com.apple.") {
                    if let Some(it) = delete_item(
                        "sys-ctr",
                        child.clone(),
                        format!("{cid}/{cname}"),
                        b,
                        l("系统应用容器缓存", "System container cache"),
                        true,
                    ) {
                        claimed.insert(child);
                        system_cache_items.push(it);
                    }
                } else if let Some(it) = delete_item(
                    "other-ctr",
                    child.clone(),
                    format!("{kind_label} · {cid}/{cname}"),
                    b,
                    reason.clone(),
                    true,
                ) {
                    claimed.insert(child);
                    other_app_items.push(it);
                }
            }
        }
    }

    // Scan ~/Library/Application Support/<App>/{Cache,Code Cache,GPUCache,DawnCache,CachedData,logs,Logs,Crashpad}
    let support_dir = format!("{home}/Library/Application Support");
    for app_dir in direct_children(&support_dir, &off_limits) {
        let dir_name = paths::last_component(&app_dir);
        if matches!(dir_name, "Broom" | "MobileSync" | "CrashReporter") {
            continue;
        }
        let matched = match_installed(dir_name);
        for sub_name in [
            "Cache",
            "Code Cache",
            "GPUCache",
            "DawnCache",
            "CachedData",
            "logs",
            "Logs",
            "Crashpad",
        ] {
            let p = format!("{app_dir}/{sub_name}");
            if !paths::exists(&p) || claimed.contains(&p) {
                continue;
            }
            let b = measure_path(&p, tree);
            if b < 256_000 {
                continue;
            }
            let is_log = matches!(sub_name, "logs" | "Logs" | "Crashpad");
            let reason = if is_log {
                l("应用运行与崩溃日志", "Application runtime & crash logs")
            } else {
                l(
                    "应用运行缓存（Electron/Chromium）",
                    "Application runtime cache",
                )
            };
            if let Some(app) = matched {
                let is_open = is_app_open(&app.path);
                if let Some(mut it) = delete_item(
                    "as-sub",
                    p.clone(),
                    format!("{dir_name}/{sub_name}"),
                    b,
                    reason,
                    !is_open,
                ) {
                    it.app = Some(app.path.clone());
                    claimed.insert(p);
                    by_app
                        .entry(app.path.clone())
                        .or_insert_with(|| (app.name.clone(), Some(app.path.clone()), Vec::new()))
                        .2
                        .push(it);
                }
            } else if let Some(it) = delete_item(
                "other-as",
                p.clone(),
                format!("{dir_name}/{sub_name}"),
                b,
                reason,
                true,
            ) {
                claimed.insert(p);
                other_app_items.push(it);
            }
        }
    }

    // Promote top named apps with >= 1 MB to individual rows; fold tiny ones into "Other Apps".
    let mut named_apps: Vec<(String, Option<String>, Vec<ReclaimItem>)> =
        by_app.into_values().collect();
    named_apps.sort_by_key(|(_, _, items)| {
        std::cmp::Reverse(items.iter().map(|i| i.estimate).sum::<u64>())
    });
    for (idx, (name, app_path, mut items)) in named_apps.into_iter().enumerate() {
        let total: u64 = items.iter().map(|i| i.estimate).sum();
        if idx < 12 && total >= 1_000_000 {
            items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
            app_groups.push(SystemJunkGroup {
                id: format!("appjunk:app:{name}"),
                title: name.clone(),
                description: l(
                    &format!("清理 {name} 缓存文件及运行日志，展开查看具体可清理项"),
                    &format!("Caches and runtime logs for {name}"),
                ),
                app_path,
                items,
            });
        } else {
            other_app_items.extend(items);
        }
    }

    if !other_app_items.is_empty() {
        other_app_items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
        app_groups.push(SystemJunkGroup {
            id: "appjunk:other".into(),
            title: l("其它应用", "Other Apps"),
            description: l(
                "其余应用的缓存及运行日志文件",
                "Caches and runtime logs from remaining apps",
            ),
            app_path: None,
            items: other_app_items,
        });
    }

    // 2c. Unused Installers (.dmg, .pkg, .mpkg) in ~/Downloads.
    let downloads_dir = format!("{home}/Downloads");
    let mut installer_items: Vec<ReclaimItem> = Vec::new();
    let mut download_other_items: Vec<ReclaimItem> = Vec::new();
    for child in direct_children(&downloads_dir, &off_limits) {
        let lower = paths::last_component(&child).to_lowercase();
        let b = measure_path(&child, tree);
        if b == 0 {
            continue;
        }
        let is_installer =
            lower.ends_with(".dmg") || lower.ends_with(".pkg") || lower.ends_with(".mpkg");
        if is_installer {
            if let Some(it) = trash_item(
                "installer",
                child.clone(),
                paths::last_component(&child),
                b,
                l(
                    "下载目录中的安装包，移到废纸篓可恢复",
                    "Installer in Downloads (moves to Trash)",
                ),
                false,
            ) {
                claimed.insert(child);
                installer_items.push(it);
            }
        } else if let Some(it) = trash_item(
            "download",
            child.clone(),
            paths::last_component(&child),
            b,
            l(
                "下载目录文件，清理前请确认可删除",
                "File in Downloads; verify before trashing",
            ),
            false,
        ) {
            download_other_items.push(it);
        }
    }
    if !installer_items.is_empty() {
        installer_items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
        app_groups.push(SystemJunkGroup {
            id: "appjunk:installers".into(),
            title: l("安装包", "Installers"),
            description: l(
                "清理不用的安装包（移到废纸篓）",
                "Unused .dmg / .pkg installers in Downloads",
            ),
            app_path: None,
            items: installer_items,
        });
    }

    // -------------------------------------------------------------------------
    // 3. System Junk (System Caches, System Logs, Broken Startup Items, iOS, Trash, Downloads)
    // -------------------------------------------------------------------------
    let mut system_groups: Vec<SystemJunkGroup> = Vec::new();

    // Saved Application State into System Caches.
    let saved_state_dir = format!("{home}/Library/Saved Application State");
    for child in direct_children(&saved_state_dir, &off_limits) {
        let b = measure_path(&child, tree);
        if b < 128_000 {
            continue;
        }
        if let Some(it) = delete_item(
            "saved-state",
            child.clone(),
            paths::last_component(&child),
            b,
            l("窗口恢复状态缓存", "Saved window state cache"),
            true,
        ) {
            system_cache_items.push(it);
        }
    }
    if !system_cache_items.is_empty() {
        system_cache_items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
        system_groups.push(SystemJunkGroup {
            id: "sysjunk:caches".into(),
            title: l("系统缓存", "System Caches"),
            description: l(
                "系统应用产生的缓存与窗口状态",
                "Caches and window states created by system apps",
            ),
            app_path: None,
            items: system_cache_items,
        });
    }

    if !system_log_items.is_empty() {
        system_log_items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
        system_groups.push(SystemJunkGroup {
            id: "sysjunk:logs".into(),
            title: l("系统日志", "System Logs"),
            description: l(
                "系统运行时产生的日志或诊断报告，用于系统监控或排错",
                "Runtime logs and diagnostic crash reports",
            ),
            app_path: None,
            items: system_log_items,
        });
    }

    // Broken user LaunchAgents (executable gone).
    let broken_agents: Vec<ReclaimItem> = startup::broken_user_agents_with(&installed)
        .into_iter()
        .filter_map(|a| {
            let b = measure_path(&a.path, tree).max(4096);
            let missing = a.executable.as_deref().unwrap_or("unknown");
            trash_item(
                "broken-agent",
                a.path,
                a.file_name,
                b,
                l(
                    &format!("指向的程序已不存在：{missing}"),
                    &format!("Target program no longer exists: {missing}"),
                ),
                true,
            )
        })
        .collect();
    if !broken_agents.is_empty() {
        system_groups.push(SystemJunkGroup {
            id: "sysjunk:broken-startup".into(),
            title: l("损坏的启动项", "Broken Startup Items"),
            description: l(
                "应用程序或服务被移除后，对应启动配置的残留文件",
                "Orphaned LaunchAgent plists whose target executable is missing",
            ),
            app_path: None,
            items: broken_agents,
        });
    }

    // iOS Photo Cache.
    let ipod_photo = format!("{home}/Pictures/iPod Photo Cache");
    if paths::exists(&ipod_photo) && !privacy::is_inside(&ipod_photo, &off_limits) {
        let b = measure_path(&ipod_photo, tree);
        if let Some(it) = delete_item(
            "ios-photo",
            ipod_photo,
            "iPod Photo Cache",
            b,
            l(
                "iOS 设备同步时产生的照片缓存",
                "Photo sync cache generated for iOS devices",
            ),
            true,
        ) {
            system_groups.push(SystemJunkGroup {
                id: "sysjunk:ios-photo".into(),
                title: l("iOS 照片缓存", "iOS Photo Cache"),
                description: l(
                    "iOS 设备同步时产生的照片缓存",
                    "Cached photo thumbnails created during iOS device sync",
                ),
                app_path: None,
                items: vec![it],
            });
        }
    }

    // iOS Software Update Cache.
    let mut ios_updates = Vec::new();
    for folder in ["iPhone Software Updates", "iPad Software Updates"] {
        let dir = format!("{home}/Library/iTunes/{folder}");
        for child in direct_children(&dir, &off_limits) {
            let b = measure_path(&child, tree);
            if b == 0 {
                continue;
            }
            if let Some(it) = delete_item(
                "ios-update",
                child.clone(),
                paths::last_component(&child),
                b,
                l("iOS 固件更新包缓存", "Cached iOS firmware update image"),
                true,
            ) {
                ios_updates.push(it);
            }
        }
    }
    if !ios_updates.is_empty() {
        ios_updates.sort_by_key(|i| std::cmp::Reverse(i.estimate));
        system_groups.push(SystemJunkGroup {
            id: "sysjunk:ios-updates".into(),
            title: l("iOS 软件升级数据缓存", "iOS Software Update Cache"),
            description: l(
                "iOS 设备同步或升级时下载的固件包缓存",
                "Downloaded iOS firmware images cached during updates",
            ),
            app_path: None,
            items: ios_updates,
        });
    }

    // iOS Device Backups (never preselected!).
    let backups_dir = format!("{home}/Library/Application Support/MobileSync/Backup");
    let mut ios_backups = Vec::new();
    for child in direct_children(&backups_dir, &off_limits) {
        let b = measure_path(&child, tree);
        if b == 0 {
            continue;
        }
        if let Some(it) = trash_item(
            "ios-backup",
            child.clone(),
            paths::last_component(&child),
            b,
            l(
                "iOS 设备本地备份，请确认不再需要",
                "Local iOS device backup",
            ),
            false,
        ) {
            ios_backups.push(it);
        }
    }
    if !ios_backups.is_empty() {
        ios_backups.sort_by_key(|i| std::cmp::Reverse(i.estimate));
        system_groups.push(SystemJunkGroup {
            id: "sysjunk:ios-backups".into(),
            title: l("iOS 设备备份", "iOS Device Backups"),
            description: l(
                "清理前请确认备份文件都是可删除的",
                "Local iPhone/iPad backups; verify before removing",
            ),
            app_path: None,
            items: ios_backups,
        });
    }

    // Trash (direct children of ~/.Trash, never preselected so user confirms).
    let trash_dir = format!("{home}/.Trash");
    let mut trash_items = Vec::new();
    for child in direct_children(&trash_dir, &off_limits) {
        let b = measure_path(&child, tree);
        if b == 0 {
            continue;
        }
        if let Some(mut it) = delete_item(
            "trash",
            child.clone(),
            paths::last_component(&child),
            b,
            l(
                "废纸篓中的项目，清理后将永久移除",
                "Item in Trash; permanently removed when cleaned",
            ),
            false,
        ) {
            it.tier = Tier::Yours;
            it.restore = None;
            trash_items.push(it);
        }
    }
    if !trash_items.is_empty() {
        trash_items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
        system_groups.push(SystemJunkGroup {
            id: "sysjunk:trash".into(),
            title: l("废纸篓", "Trash"),
            description: l(
                "清理前请确认废纸篓中的文件都是可删除的",
                "Items currently in your Trash; verify before emptying",
            ),
            app_path: None,
            items: trash_items,
        });
    }

    // Downloads (non-installer files, never preselected).
    if !download_other_items.is_empty() {
        download_other_items.sort_by_key(|i| std::cmp::Reverse(i.estimate));
        download_other_items.truncate(50);
        system_groups.push(SystemJunkGroup {
            id: "sysjunk:downloads".into(),
            title: l("下载", "Downloads"),
            description: l(
                "清理前请确认下载中的文件都是可删除的",
                "Files in ~/Downloads; verify before moving to Trash",
            ),
            app_path: None,
            items: download_other_items,
        });
    }

    SystemScanReport {
        created_at: fmt::now(),
        categories: vec![
            SystemCategory {
                kind: SystemCategoryKind::SystemJunk,
                groups: system_groups,
            },
            SystemCategory {
                kind: SystemCategoryKind::AppJunk,
                groups: app_groups,
            },
            SystemCategory {
                kind: SystemCategoryKind::InternetJunk,
                groups: internet_groups,
            },
        ],
    }
}
