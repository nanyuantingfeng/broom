//! The model recognizers produce: things a person recognizes, and the actions that reclaim them.

use std::collections::HashSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::fmt::{self, Timestamp, l};
use crate::tree::ScanTree;

/// Something a person recognizes: a project, a cache, a model store.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThingKind {
    // New kinds go at the end: `broom things` numbers items in report order.
    Project,
    Media,
    DevCache,
    Model,
    App,
    AppData,
    System,
    LargeFile,
    Browser,
}

impl ThingKind {
    pub const ALL: [ThingKind; 9] = [
        ThingKind::Project,
        ThingKind::Media,
        ThingKind::DevCache,
        ThingKind::Model,
        ThingKind::App,
        ThingKind::AppData,
        ThingKind::System,
        ThingKind::LargeFile,
        ThingKind::Browser,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            ThingKind::Project => "project",
            ThingKind::Media => "media",
            ThingKind::DevCache => "devCache",
            ThingKind::Model => "model",
            ThingKind::App => "app",
            ThingKind::AppData => "appData",
            ThingKind::System => "system",
            ThingKind::LargeFile => "largeFile",
            ThingKind::Browser => "browser",
        }
    }

    pub fn title(&self) -> String {
        match self {
            ThingKind::Project => l("项目", "Projects"),
            ThingKind::Media => l("媒体", "Media"),
            ThingKind::DevCache => l("缓存", "Caches"),
            ThingKind::Model => l("模型", "Models"),
            ThingKind::App => l("应用", "Apps"),
            ThingKind::AppData => l("数据", "Data"),
            ThingKind::System => l("系统", "System"),
            ThingKind::LargeFile => l("大文件", "Larges"),
            ThingKind::Browser => l("浏览器", "Browsers"),
        }
    }
}

/// How an item may be reclaimed, from safest to most personal. Stored by raw value in reports;
/// `Erase` (4) sorts between `Yours` and `Guide`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(into = "u8", try_from = "u8")]
pub enum Tier {
    /// Nothing is lost (clone merge).
    Lossless = 0,
    /// Can be rebuilt / re-downloaded.
    Regenerable = 1,
    /// Your own files: goes to the Trash.
    Yours = 2,
    /// We only explain how to clean it.
    Guide = 3,
    /// Records erased for privacy (browser history, cookies): gone for good.
    Erase = 4,
}

impl Tier {
    /// Order from safest to most personal; `Guide` stays last.
    fn rank(&self) -> u8 {
        match self {
            Tier::Lossless => 0,
            Tier::Regenerable => 1,
            Tier::Yours => 2,
            Tier::Erase => 3,
            Tier::Guide => 4,
        }
    }

    pub fn title(&self) -> String {
        match self {
            Tier::Lossless => l("无损", "lossless"),
            Tier::Regenerable => l("可再生", "regenerable"),
            Tier::Yours => l("你的文件", "yours"),
            Tier::Erase => l("永久清除", "erased"),
            Tier::Guide => l("仅指引", "guide only"),
        }
    }
}

impl PartialOrd for Tier {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Tier {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.rank().cmp(&other.rank())
    }
}

impl From<Tier> for u8 {
    fn from(t: Tier) -> u8 {
        t as u8
    }
}

impl TryFrom<u8> for Tier {
    type Error = String;

    fn try_from(v: u8) -> Result<Tier, String> {
        Ok(match v {
            0 => Tier::Lossless,
            1 => Tier::Regenerable,
            2 => Tier::Yours,
            3 => Tier::Guide,
            4 => Tier::Erase,
            _ => return Err(format!("unknown tier {v}")),
        })
    }
}

/// A directory's identity on disk: the device it is on and its inode. Two folders at the same
/// path at different times have different identities.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderID {
    pub device: u64,
    pub inode: u64,
}

impl FolderID {
    /// The identity of the directory at `path` (symlinks followed), or None when it is not one.
    pub fn of(path: &str) -> Option<FolderID> {
        let st = std::fs::metadata(path).ok()?;
        use std::os::unix::fs::MetadataExt;
        st.is_dir().then_some(FolderID {
            device: st.dev() as u32 as u64,
            inode: st.ino(),
        })
    }
}

/// What a `.command` (or a plain delete) will clear, when another tool decides where that is.
/// The executor asks the tool again right before running it, so a list that went stale cannot
/// clear a folder the person never saw; a cache the tool has since moved to is left alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CommandTarget {
    /// `bun pm cache` from `project` must still name `path`, whose real path was `real`.
    BunCache {
        project: String,
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        real: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<FolderID>,
    },
    /// No bun to run: the folder itself is deleted. It must still be that directory, and bun
    /// must still be missing.
    BunCacheDelete {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        real: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        folder: Option<FolderID>,
    },
}

impl CommandTarget {
    /// The folder the action must still clear before it runs.
    pub fn path(&self) -> &str {
        match self {
            CommandTarget::BunCache { path, .. } | CommandTarget::BunCacheDelete { path, .. } => {
                path
            }
        }
    }

    /// The canonical path of a path now, for the plan to be compared against.
    pub fn canonical(path: &str) -> String {
        crate::paths::canonical(path)
    }

    /// Still a folder, not a file that took its place after the preview.
    pub fn is_directory(path: &str) -> bool {
        crate::paths::is_directory(path)
    }

    /// Why `path` is no longer the directory the plan verified, or None when it still is.
    /// A plan without that identity predates the check and asks for a fresh scan.
    fn replaced(path: &str, folder: &Option<FolderID>, done: &str) -> Option<String> {
        let Some(folder) = folder else {
            return Some(l(
                "这份列表记不得当初确认的目录，重新扫描后再清理",
                "this list doesn't record which folder it verified; scan again before cleaning",
            ));
        };
        if FolderID::of(path) != Some(*folder) {
            return Some(l(
                &format!("{} 已经换成了另一个目录，{done}", fmt::tilde(path)),
                &format!(
                    "{} has been replaced by another folder; {done}",
                    fmt::tilde(path)
                ),
            ));
        }
        None
    }

    /// Why the action must not run now, or None when it still clears the planned folder.
    /// `installed` says whether a tool can be run now; it decides whether the no-bun delete is
    /// still the right action. `current` asks the recognizer which folder bun clears now.
    pub fn mismatch(
        &self,
        current: &dyn Fn(&str) -> Option<String>,
        installed: &dyn Fn(&str) -> bool,
    ) -> Option<String> {
        match self {
            CommandTarget::BunCache {
                project,
                path,
                real,
                folder,
            } => {
                if !crate::paths::exists(&format!("{project}/package.json")) {
                    return Some(l(
                        &format!("准备用的项目 {} 不见了，没有清理", fmt::tilde(project)),
                        &format!(
                            "the project it would run in ({}) is gone; nothing was removed",
                            fmt::tilde(project)
                        ),
                    ));
                }
                let planned = real.as_ref()?;
                if !Self::is_directory(path) {
                    return Some(l(
                        &format!("{} 不是一个目录（或已不存在），没有清理", fmt::tilde(path)),
                        &format!(
                            "{} is not a folder (or is gone); nothing was removed",
                            fmt::tilde(path)
                        ),
                    ));
                }
                let Some(now) = current(project) else {
                    return Some(l(
                        "没法确认 bun 现在会清哪个目录，没有清理",
                        "can't tell which folder bun would clear now; nothing was removed",
                    ));
                };
                if Self::canonical(&now) != *planned {
                    return Some(l(
                        &format!(
                            "bun 现在清的是 {}，不是 {}，没有清理",
                            fmt::tilde(&now),
                            fmt::tilde(path)
                        ),
                        &format!(
                            "bun now clears {}, not {}; nothing was removed",
                            fmt::tilde(&now),
                            fmt::tilde(path)
                        ),
                    ));
                }
                // The listed folder itself may have been moved or turned into a symlink since.
                if Self::canonical(path) != *planned {
                    return Some(l(
                        &format!(
                            "列出的目录 {} 已经被改到别处（符号链接或移动过），没有清理",
                            fmt::tilde(path)
                        ),
                        &format!(
                            "the listed folder ({}) has been moved or turned into a symlink; nothing was removed",
                            fmt::tilde(path)
                        ),
                    ));
                }
                Self::replaced(path, folder, &l("没有清理", "nothing was removed"))
            }
            CommandTarget::BunCacheDelete { path, real, folder } => {
                let planned = real.as_ref()?;
                // The plan deletes the folder only because bun was missing. If bun can run now
                // (installed since, or this run sees another PATH), its own command is the
                // right way, and that needs a fresh scan to verify where it clears.
                if installed("bun") {
                    return Some(l(
                        "bun 现在可以用了，应该用它自己的命令清理，重新扫描后再清理",
                        "bun is available now, so its own command should clear the cache; scan again before cleaning",
                    ));
                }
                // Refuse anything that is no longer that directory: a symlink, a plain file, or
                // a folder reached through a parent that was redirected since the preview.
                if crate::paths::is_symlink(path) {
                    return Some(l(
                        &format!("{} 现在是符号链接，没有删除", fmt::tilde(path)),
                        &format!("{} is a symlink now; nothing was deleted", fmt::tilde(path)),
                    ));
                }
                if !Self::is_directory(path) {
                    return Some(l(
                        &format!("{} 不是一个目录（或已不存在），没有删除", fmt::tilde(path)),
                        &format!(
                            "{} is not a folder (or is gone); nothing was deleted",
                            fmt::tilde(path)
                        ),
                    ));
                }
                if Self::canonical(path) != *planned {
                    return Some(l(
                        &format!(
                            "列出的目录 {} 已经被改到别处（符号链接或移动过），没有删除",
                            fmt::tilde(path)
                        ),
                        &format!(
                            "the listed folder ({}) has been moved or turned into a symlink; nothing was deleted",
                            fmt::tilde(path)
                        ),
                    ));
                }
                Self::replaced(path, folder, &l("没有删除", "nothing was deleted"))
            }
        }
    }
}

/// What reclaims an item's space.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReclaimAction {
    /// Removed directly (regenerable).
    Delete {
        path: String,
    },
    /// Several small regenerable dirs.
    DeleteAll {
        paths: Vec<String>,
    },
    /// Moved to the Trash.
    Trash {
        path: String,
    },
    /// A tool's own cleanup.
    Command {
        argv: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    /// Runs DELETE / UPDATE statements on another program's SQLite database (a browser's
    /// history), in one transaction, then compacts it. Statements on tables that don't exist
    /// are skipped. Never preselected.
    Erase {
        db: String,
        sql: Vec<String>,
    },
    Compound {
        actions: Vec<ReclaimAction>,
    },
    /// Nothing is removed (instructions only). Encoded as `{"none": {}}`, like the Swift reports.
    #[serde(with = "none_action")]
    None,
}

impl ReclaimAction {
    /// Paths it removes (deletes or moves to the Trash). An erased database is not removed.
    pub fn paths(&self) -> Vec<&str> {
        match self {
            ReclaimAction::Delete { path } | ReclaimAction::Trash { path } => vec![path.as_str()],
            ReclaimAction::DeleteAll { paths } => paths.iter().map(String::as_str).collect(),
            ReclaimAction::Compound { actions } => {
                actions.iter().flat_map(ReclaimAction::paths).collect()
            }
            ReclaimAction::Command { .. } | ReclaimAction::Erase { .. } | ReclaimAction::None => {
                Vec::new()
            }
        }
    }

    /// Zero-allocation check for whether this action directly removes `target`.
    pub fn contains_path(&self, target: &str) -> bool {
        match self {
            ReclaimAction::Delete { path } | ReclaimAction::Trash { path } => path == target,
            ReclaimAction::DeleteAll { paths } => paths.iter().any(|p| p == target),
            ReclaimAction::Compound { actions } => actions.iter().any(|a| a.contains_path(target)),
            ReclaimAction::Command { .. } | ReclaimAction::Erase { .. } | ReclaimAction::None => {
                false
            }
        }
    }

    /// Databases it erases records from.
    pub fn databases(&self) -> Vec<&str> {
        match self {
            ReclaimAction::Erase { db, .. } => vec![db.as_str()],
            ReclaimAction::Compound { actions } => {
                actions.iter().flat_map(ReclaimAction::databases).collect()
            }
            _ => Vec::new(),
        }
    }

    /// Everything it removes goes to the Trash: an app being uninstalled, your own files.
    pub fn is_trash_only(&self) -> bool {
        match self {
            ReclaimAction::Trash { .. } => true,
            ReclaimAction::Compound { actions } => {
                !actions.is_empty() && actions.iter().all(ReclaimAction::is_trash_only)
            }
            _ => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReclaimItem {
    pub id: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Occupied bytes.
    pub bytes: u64,
    /// What we expect to free (may be lower).
    pub estimate: u64,
    #[serde(default)]
    pub estimate_is_lower_bound: bool,
    pub tier: Tier,
    pub action: ReclaimAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restore: Option<String>,
    pub reason: String,
    pub preselected: bool,
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Items this one already includes; selecting it makes them redundant.
    #[serde(default)]
    pub covers: Vec<String>,
    /// The installed app (its bundle path) this item belongs to. Clean Up skips the item while
    /// that app is open; uninstalling stops what it left running in the background.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// How many records an `.erase` item clears (history entries, cookies), when known. Shown
    /// instead of a size: erasing records frees next to nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<usize>,
    /// What a `.command` will clear, when another tool decides where that is. The executor
    /// asks the tool again right before running it, because the list can be minutes old.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<CommandTarget>,
}

impl ReclaimItem {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: impl Into<String>,
        label: impl Into<String>,
        path: Option<String>,
        bytes: u64,
        estimate: Option<u64>,
        tier: Tier,
        action: ReclaimAction,
        restore: Option<String>,
        reason: impl Into<String>,
        preselected: bool,
    ) -> ReclaimItem {
        ReclaimItem {
            id: id.into(),
            label: label.into(),
            path,
            bytes,
            estimate: estimate.unwrap_or(bytes),
            estimate_is_lower_bound: false,
            tier,
            action,
            restore,
            reason: reason.into(),
            preselected,
            warnings: Vec::new(),
            covers: Vec::new(),
            app: None,
            records: None,
            target: None,
        }
    }

    pub fn item_path(&self) -> &str {
        self.path.as_deref().unwrap_or("")
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thing {
    pub id: String,
    pub kind: ThingKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_active: Option<Timestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub items: Vec<ReclaimItem>,
}

impl Thing {
    pub fn new(
        id: impl Into<String>,
        kind: ThingKind,
        title: impl Into<String>,
        path: Option<String>,
        bytes: u64,
    ) -> Thing {
        Thing {
            id: id.into(),
            kind,
            title: title.into(),
            path,
            bytes,
            last_active: None,
            activity_source: None,
            detail: None,
            items: Vec::new(),
        }
    }

    /// Best case for this thing: items another item already includes are not added twice.
    pub fn reclaimable(&self) -> u64 {
        if !self.items.iter().any(|i| !i.covers.is_empty()) {
            return self
                .items
                .iter()
                .filter(|i| i.tier < Tier::Guide)
                .map(|i| i.estimate)
                .sum();
        }
        let covered: HashSet<&str> = self
            .items
            .iter()
            .flat_map(|i| i.covers.iter().map(String::as_str))
            .collect();
        self.items
            .iter()
            .filter(|i| i.tier < Tier::Guide && !covered.contains(i.id.as_str()))
            .map(|i| i.estimate)
            .sum()
    }

    pub fn preselected_bytes(&self) -> u64 {
        self.items
            .iter()
            .filter(|i| i.preselected)
            .map(|i| i.estimate)
            .sum()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub created_at: Timestamp,
    pub volume_total: u64,
    pub volume_free: u64,
    pub scanned: u64,
    pub things: Vec<Thing>,
    /// The language its labels and reasons were written in (`fmt::language`); absent in older reports.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
}

impl Report {
    pub fn new(
        created_at: Timestamp,
        volume_total: u64,
        volume_free: u64,
        scanned: u64,
        things: Vec<Thing>,
    ) -> Report {
        Report {
            created_at,
            volume_total,
            volume_free,
            scanned,
            things,
            language: Some(fmt::language().to_string()),
        }
    }

    pub fn preselected(&self) -> u64 {
        Planner::plan(&self.things, None).freed
    }

    /// The items that act on exactly this path (as their own path or one their action removes),
    /// with the thing each is in: what the map can add to Clean Up. Never a prefix match: a
    /// file inside a project's `node_modules` is not that item. Guide items can't be selected.
    pub fn items_at(path: &str, things: &[Thing]) -> Vec<(Thing, ReclaimItem)> {
        things
            .iter()
            .flat_map(|t| {
                t.items
                    .iter()
                    .filter(|i| {
                        i.tier < Tier::Guide
                            && (i.path.as_deref() == Some(path) || i.action.contains_path(path))
                    })
                    .map(move |i| (t.clone(), i.clone()))
            })
            .collect()
    }
}

/// Everything recognizers need, shared across them.
pub struct RecognizeContext<'a> {
    pub tree: &'a ScanTree,
    pub activity: &'a crate::insights::ActivityIndex,
    pub now: Timestamp,
    pub sleep_after_days: i64,
    pub home: String,
    /// Look everywhere in the tree, not just in the home folder: external disks, and test fixtures.
    pub allow_any_path: bool,
    /// Folders recognizers must not read files in (user-visible paths): see `Privacy`.
    pub off_limits: Vec<String>,
}

impl<'a> RecognizeContext<'a> {
    pub fn new(
        tree: &'a ScanTree,
        activity: &'a crate::insights::ActivityIndex,
        now: Timestamp,
        sleep_after_days: i64,
        home: String,
    ) -> Self {
        RecognizeContext {
            tree,
            activity,
            now,
            sleep_after_days,
            home,
            allow_any_path: false,
            off_limits: Vec::new(),
        }
    }

    pub fn is_off_limits(&self, path: &str) -> bool {
        crate::privacy::is_inside(path, &self.off_limits)
    }

    pub fn size(&self, path: &str) -> u64 {
        self.tree.find(path).map(|n| self.tree.size(n)).unwrap_or(0)
    }

    pub fn days_since(&self, d: Option<Timestamp>) -> Option<i64> {
        d.map(|d| ((self.now - d) / 86400.0) as i64)
    }
}

/// Turns a selection into concrete steps, removing items another selected item already covers.
pub struct Planner;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub items: Vec<ReclaimItem>,
    pub freed: u64,
}

impl Planner {
    /// `selected == None` means "the preselected items".
    pub fn plan(things: &[Thing], selected: Option<&HashSet<String>>) -> Plan {
        let all: Vec<&ReclaimItem> = things
            .iter()
            .flat_map(|t| t.items.iter())
            .filter(|i| i.tier < Tier::Guide)
            .collect();
        // Erasing records is never anyone's default, whatever an item says.
        let mut chosen: Vec<ReclaimItem> = all
            .into_iter()
            .filter(|item| match selected {
                Some(s) => s.contains(&item.id),
                None => item.preselected && item.tier != Tier::Erase,
            })
            .cloned()
            .collect();
        let covered: HashSet<String> = chosen
            .iter()
            .flat_map(|i| i.covers.iter().cloned())
            .collect();
        chosen.retain(|i| !covered.contains(&i.id));
        Plan {
            freed: chosen.iter().map(|i| i.estimate).sum(),
            items: chosen,
        }
    }
}

/// A report and the tree it was made from, as the app and the CLI share them.
pub type Shared = Arc<ScanTree>;

/// Swift's Codable spells a case without values `{"none": {}}`.
mod none_action {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Empty {}
        Empty {}.serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<(), D::Error> {
        #[derive(Deserialize)]
        struct Empty {}
        Empty::deserialize(deserializer).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_json_matches_the_swift_format() {
        let mut item = ReclaimItem::new(
            "a",
            "Label",
            Some("/p".into()),
            10,
            None,
            Tier::Yours,
            ReclaimAction::Trash { path: "/p".into() },
            None,
            "why",
            false,
        );
        item.estimate_is_lower_bound = true;
        let thing = Thing::new("t", ThingKind::LargeFile, "T", None, 10);
        let mut report = Report::new(1_700_000_000.5, 1, 2, 3, vec![thing]);
        report.things[0].items = vec![
            item.clone(),
            ReclaimItem::new(
                "n",
                "N",
                None,
                0,
                None,
                Tier::Guide,
                ReclaimAction::None,
                None,
                "how",
                false,
            ),
        ];
        let v = serde_json::to_value(&report).expect("json");
        let o = v.as_object().expect("object");
        assert!(o.contains_key("createdAt") && o.contains_key("volumeTotal"));
        let items = v["things"][0]["items"].as_array().expect("items");
        assert_eq!(items[0]["estimateIsLowerBound"], true);
        assert_eq!(
            items[0]["action"],
            serde_json::json!({"trash": {"path": "/p"}})
        );
        assert_eq!(items[1]["action"], serde_json::json!({"none": {}}));
        assert!(items[1].get("path").is_none());
        let back: Report = serde_json::from_value(v).expect("decode");
        assert_eq!(
            serde_json::to_value(back).expect("json"),
            serde_json::to_value(&report).expect("json")
        );
    }
}
