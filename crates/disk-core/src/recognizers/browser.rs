//! What browsers keep about where you've been: history, download lists, cookies, form entries,
//! the last session's tabs, and their caches. One group per browser profile.
//!
//! Records are erased from the browser's own databases (`.erase`, never preselected, only while
//! the browser is closed: the item carries the app, and the database must not be locked).
//! Caches are deleted like any rebuildable cache. Saved passwords, bookmarks, addresses, cards,
//! extensions and their settings are never touched. Local Storage and IndexedDB are left alone
//! too: extensions keep their settings there.
//!
//! Safari is guidance only, apart from its cache: it syncs history through iCloud, and only
//! Safari's own Clear History removes it on your other devices as well.

use std::collections::HashSet;

use crate::fmt::{self, l};
use crate::foreign_db;
use crate::model::{ReclaimAction, ReclaimItem, RecognizeContext, Thing, ThingKind, Tier};
use crate::paths;

use super::app::{App, AppRecognizer};

pub struct BrowserRecognizer;

struct Chromium {
    title: &'static str,
    ids: [&'static str; 1],
    /// User data folder, under Application Support.
    data: &'static str,
    /// Its cache folder, under `~/Library/Caches`.
    caches: &'static str,
}

const CHROMIUM: [Chromium; 12] = [
    Chromium {
        title: "Google Chrome",
        ids: ["com.google.Chrome"],
        data: "Google/Chrome",
        caches: "Google/Chrome",
    },
    Chromium {
        title: "Chrome Beta",
        ids: ["com.google.Chrome.beta"],
        data: "Google/Chrome Beta",
        caches: "Google/Chrome Beta",
    },
    Chromium {
        title: "Chrome Canary",
        ids: ["com.google.Chrome.canary"],
        data: "Google/Chrome Canary",
        caches: "Google/Chrome Canary",
    },
    Chromium {
        title: "Chromium",
        ids: ["org.chromium.Chromium"],
        data: "Chromium",
        caches: "Chromium",
    },
    Chromium {
        title: "Microsoft Edge",
        ids: ["com.microsoft.edgemac"],
        data: "Microsoft Edge",
        caches: "Microsoft Edge",
    },
    Chromium {
        title: "Brave",
        ids: ["com.brave.Browser"],
        data: "BraveSoftware/Brave-Browser",
        caches: "BraveSoftware/Brave-Browser",
    },
    Chromium {
        title: "Arc",
        ids: ["company.thebrowser.Browser"],
        data: "Arc/User Data",
        caches: "Arc/User Data",
    },
    Chromium {
        title: "Dia",
        ids: ["company.thebrowser.dia"],
        data: "Dia/User Data",
        caches: "Dia/User Data",
    },
    Chromium {
        title: "Vivaldi",
        ids: ["com.vivaldi.Vivaldi"],
        data: "Vivaldi",
        caches: "Vivaldi",
    },
    Chromium {
        title: "Opera",
        ids: ["com.operasoftware.Opera"],
        data: "com.operasoftware.Opera",
        caches: "com.operasoftware.Opera",
    },
    Chromium {
        title: "Comet",
        ids: ["ai.perplexity.comet"],
        data: "Comet",
        caches: "Comet",
    },
    Chromium {
        title: "Yandex",
        ids: ["ru.yandex.desktop.yandex-browser"],
        data: "Yandex/YandexBrowser",
        caches: "Yandex/YandexBrowser",
    },
];

struct Gecko {
    title: &'static str,
    ids: [&'static str; 3],
    /// The folder with `profiles.ini`, under Application Support.
    data: &'static str,
    caches: &'static str,
}

const GECKO: [Gecko; 5] = [
    Gecko {
        title: "Firefox",
        ids: [
            "org.mozilla.firefox",
            "org.mozilla.firefoxdeveloperedition",
            "org.mozilla.nightly",
        ],
        data: "Firefox",
        caches: "Firefox",
    },
    Gecko {
        title: "Zen",
        ids: ["app.zen-browser.zen", "", ""],
        data: "zen",
        caches: "zen",
    },
    Gecko {
        title: "LibreWolf",
        ids: ["io.gitlab.librewolf-community", "", ""],
        data: "librewolf",
        caches: "librewolf",
    },
    Gecko {
        title: "Waterfox",
        ids: ["net.waterfox.waterfox", "", ""],
        data: "Waterfox",
        caches: "Waterfox",
    },
    Gecko {
        title: "Floorp",
        ids: ["one.ablaze.floorp", "", ""],
        data: "Floorp",
        caches: "Floorp",
    },
];

/// Inside a Chromium profile: caches the browser rebuilds as you browse.
const PROFILE_CACHES: [&str; 8] = [
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "Service Worker/CacheStorage",
    "Service Worker/ScriptCache",
];
/// Next to the profiles, shared by all of them.
const SHARED_CACHES: [&str; 4] = [
    "GrShaderCache",
    "ShaderCache",
    "GraphiteDawnCache",
    "GPUPersistentCache",
];
/// History tables that stay with the downloads list, and sync bookkeeping that stays put.
const DOWNLOAD_TABLES: [&str; 4] = [
    "downloads",
    "downloads_url_chains",
    "downloads_slices",
    "downloads_reroute_info",
];

pub struct Profile {
    path: String,
    folder: String,
    name: String,
}

impl BrowserRecognizer {
    /// `covered`: cache folders already offered elsewhere (an app's own caches item).
    /// `support`, `caches`, `safari`: where to look; the user's Library by default (tests use fixtures).
    pub fn recognize(
        ctx: &RecognizeContext,
        apps: Option<&[App]>,
        covered: &[String],
    ) -> Vec<Thing> {
        let lib = format!("{}/Library", ctx.home);
        Self::recognize_in(
            ctx,
            apps,
            covered,
            &paths::append(&lib, "Application Support"),
            &paths::append(&lib, "Caches"),
            &paths::append(&lib, "Safari"),
        )
    }

    pub fn recognize_in(
        ctx: &RecognizeContext,
        apps: Option<&[App]>,
        covered: &[String],
        support: &str,
        caches: &str,
        safari: &str,
    ) -> Vec<Thing> {
        let own;
        let installed: &[App] = match apps {
            Some(a) => a,
            None => {
                own = AppRecognizer::installed(&[
                    "/Applications".to_string(),
                    format!("{}/Applications", ctx.home),
                ]);
                &own
            }
        };
        let app = |ids: &[&str]| {
            installed
                .iter()
                .find(|a| ids.contains(&a.id.as_str()))
                .map(|a| a.path.clone())
        };

        let mut things: Vec<Thing> = Vec::new();
        for b in &CHROMIUM {
            let dir = paths::append(support, b.data);
            if ctx.is_off_limits(&dir) || !is_dir(&dir) {
                continue;
            }
            let profiles = chromium_profiles(&dir);
            for (n, p) in profiles.iter().enumerate() {
                let title = if profiles.len() > 1 {
                    format!("{} · {}", b.title, p.name)
                } else {
                    b.title.to_string()
                };
                let mut cache: Vec<String> = PROFILE_CACHES
                    .iter()
                    .map(|c| paths::append(&p.path, c))
                    .collect();
                cache.push(format!("{}/{}/{}", caches, b.caches, p.folder));
                if n == 0 {
                    cache.extend(SHARED_CACHES.iter().map(|c| paths::append(&dir, c)));
                }
                if let Some(t) = chromium_thing(
                    ctx,
                    &title,
                    &p.path,
                    &cache,
                    app(&b.ids).as_deref(),
                    covered,
                ) {
                    things.push(t);
                }
            }
        }
        for b in &GECKO {
            let dir = paths::append(support, b.data);
            if ctx.is_off_limits(&dir) || !is_dir(&dir) {
                continue;
            }
            let profiles = gecko_profiles(&dir);
            for p in &profiles {
                let title = if profiles.len() > 1 {
                    format!("{} · {}", b.title, p.name)
                } else {
                    b.title.to_string()
                };
                let cache = format!(
                    "{}/{}/Profiles/{}",
                    caches,
                    b.caches,
                    paths::last_component(&p.path)
                );
                if let Some(t) = gecko_thing(
                    ctx,
                    &title,
                    &p.path,
                    &cache,
                    app(&b.ids).as_deref(),
                    covered,
                ) {
                    things.push(t);
                }
            }
        }
        if let Some(t) = safari_thing(ctx, safari, caches, covered) {
            things.push(t);
        }
        things
    }
}

// ---- Chromium

/// Profiles named in "Local State", or the usual folder names; only those with a history or cookies.
pub fn chromium_profiles(dir: &str) -> Vec<Profile> {
    // Opera keeps its one profile in the folder itself.
    if paths::exists(&format!("{dir}/History")) {
        return vec![Profile {
            path: dir.to_string(),
            folder: String::new(),
            name: paths::last_component(dir).to_string(),
        }];
    }
    let mut names: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if let Some(cache) = std::fs::read(format!("{dir}/Local State"))
        .ok()
        .and_then(|d| serde_json::from_slice::<serde_json::Value>(&d).ok())
        .and_then(|j| j.get("profile")?.get("info_cache")?.as_object().cloned())
    {
        for (folder, v) in cache {
            names.insert(
                folder.clone(),
                v.get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or(&folder)
                    .to_string(),
            );
        }
    }
    let folders: Vec<String> = std::fs::read_dir(dir)
        .map(|r| {
            r.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    let mut candidates: Vec<String> = names
        .keys()
        .cloned()
        .chain(
            folders
                .into_iter()
                .filter(|f| f == "Default" || f.starts_with("Profile ")),
        )
        .collect();
    // Default first, then Profile 2 before Profile 10.
    let natural = |a: &str| {
        a.chars()
            .map(|c| {
                if c.is_ascii_digit() {
                    c as u32
                } else {
                    c as u32 + 0x100
                }
            })
            .collect::<Vec<u32>>()
    };
    candidates.sort_by(|a, b| {
        (a != "Default")
            .cmp(&(b != "Default"))
            .then_with(|| natural(a).cmp(&natural(b)))
    });
    candidates.dedup();
    candidates
        .into_iter()
        .filter_map(|folder| {
            let p = paths::append(dir, &folder);
            if !["History", "Cookies", "Network/Cookies"]
                .iter()
                .any(|f| paths::exists(&paths::append(&p, f)))
            {
                return None;
            }
            Some(Profile {
                name: names
                    .get(&folder)
                    .cloned()
                    .unwrap_or_else(|| folder.clone()),
                path: p,
                folder,
            })
        })
        .collect()
}

fn chromium_thing(
    ctx: &RecognizeContext,
    title: &str,
    p: &str,
    cache: &[String],
    app: Option<&str>,
    covered: &[String],
) -> Option<Thing> {
    let mut items: Vec<ReclaimItem> = Vec::new();
    let sync = l(
        "只清这台 Mac 上的；开了同步的话，账号里的记录要在网上另外删",
        "only on this Mac; with sync on, delete your account's copy online too",
    );
    let history = format!("{p}/History");
    if let Some(snap) = foreign_db::SnapshotDb::open(&history) {
        let tables = snap.tables();
        let urls = snap.count("urls", None).unwrap_or(0);
        if urls > 0 {
            let mut wipe: Vec<String> = tables
                .iter()
                .filter(|t| {
                    !DOWNLOAD_TABLES.contains(&t.as_str())
                        && t.as_str() != "meta"
                        && !t.starts_with("sqlite_")
                        && !t.ends_with("_sync_metadata")
                })
                .cloned()
                .collect();
            wipe.sort();
            let mut acts: Vec<ReclaimAction> = vec![ReclaimAction::Erase {
                db: history.clone(),
                sql: wipe.iter().map(|t| foreign_db::delete_all(t)).collect(),
            }];
            // Built from history: top sites, address-bar shortcuts, typing predictions, history search.
            for side in [
                "Top Sites",
                "Shortcuts",
                "Network Action Predictor",
                "HistoryEmbeddings",
            ] {
                let Some(t) = foreign_db::tables(&format!("{p}/{side}")) else {
                    continue;
                };
                let mut rows: Vec<String> = t
                    .into_iter()
                    .filter(|t| t != "meta" && !t.starts_with("sqlite_"))
                    .collect();
                rows.sort();
                if !rows.is_empty() {
                    acts.push(ReclaimAction::Erase {
                        db: format!("{p}/{side}"),
                        sql: rows.iter().map(|t| foreign_db::delete_all(t)).collect(),
                    });
                }
            }
            if paths::exists(&format!("{p}/Visited Links")) {
                acts.push(ReclaimAction::Delete {
                    path: format!("{p}/Visited Links"),
                });
            }
            let mut it = ReclaimItem::new(
                format!("browser:history:{p}"),
                l("浏览记录", "Browsing history"),
                None,
                0,
                None,
                Tier::Erase,
                ReclaimAction::Compound { actions: acts },
                None,
                l(
                    &format!(
                        "{} 个网址的访问记录，还有搜索词、常去的网站和地址栏建议",
                        fmt::count(urls as i64)
                    ),
                    &format!(
                        "visits to {} addresses, plus search terms, top sites and address-bar suggestions",
                        fmt::count(urls as i64)
                    ),
                ),
                false,
            );
            it.warnings = vec![sync];
            it.app = app.map(String::from);
            it.records = Some(urls);
            items.push(it);
        }
        let downloads = snap.count("downloads", None).unwrap_or(0);
        if downloads > 0 {
            let mut it = ReclaimItem::new(
                format!("browser:downloads:{p}"),
                l("下载记录", "Download history"),
                None,
                0,
                None,
                Tier::Erase,
                ReclaimAction::Erase {
                    db: history.clone(),
                    sql: DOWNLOAD_TABLES
                        .iter()
                        .filter(|t| tables.contains(**t))
                        .map(|t| foreign_db::delete_all(t))
                        .collect(),
                },
                None,
                l(
                    &format!(
                        "下载列表里的 {} 条记录；下载下来的文件不动",
                        fmt::count(downloads as i64)
                    ),
                    &format!(
                        "{} entries in the downloads list; the files themselves stay",
                        fmt::count(downloads as i64)
                    ),
                ),
                false,
            );
            it.app = app.map(String::from);
            it.records = Some(downloads);
            items.push(it);
        }
    }
    for db in [format!("{p}/Network/Cookies"), format!("{p}/Cookies")] {
        let Some(n) = foreign_db::count(&db, "cookies", None) else {
            continue;
        };
        if n > 0 {
            let mut it = ReclaimItem::new(
                format!("browser:cookies:{p}"),
                "Cookie",
                None,
                0,
                None,
                Tier::Erase,
                ReclaimAction::Erase {
                    db,
                    sql: vec![foreign_db::delete_all("cookies")],
                },
                None,
                l(
                    &format!(
                        "网站存在浏览器里的 {} 个 Cookie，用来记住登录和跟踪访问",
                        fmt::count(n as i64)
                    ),
                    &format!(
                        "{} cookies websites keep to remember logins and follow visits",
                        fmt::count(n as i64)
                    ),
                ),
                false,
            );
            it.warnings = vec![l(
                "清掉后所有网站都要重新登录",
                "signs you out of every website",
            )];
            it.app = app.map(String::from);
            it.records = Some(n);
            items.push(it);
        }
        break;
    }
    let web_data = format!("{p}/Web Data");
    if let Some(snap) = foreign_db::SnapshotDb::open(&web_data) {
        let tables = snap.tables();
        // Newer versions call the form entries table "autocomplete".
        let forms: Vec<&str> = ["autocomplete", "autofill"]
            .into_iter()
            .filter(|t| tables.contains(*t))
            .collect();
        let n: usize = forms
            .iter()
            .map(|t| snap.count(t, None).unwrap_or(0))
            .sum();
        if n > 0 {
            let mut it = ReclaimItem::new(
                format!("browser:forms:{p}"),
                l("表单自动填充记录", "Autofill form entries"),
                None,
                0,
                None,
                Tier::Erase,
                ReclaimAction::Erase {
                    db: web_data.clone(),
                    sql: forms.iter().map(|t| foreign_db::delete_all(t)).collect(),
                },
                None,
                l(
                    &format!(
                        "在网页表单里输过的 {} 条内容；保存的密码、地址和银行卡不动",
                        fmt::count(n as i64)
                    ),
                    &format!(
                        "{} things typed into web forms; saved passwords, addresses and cards stay",
                        fmt::count(n as i64)
                    ),
                ),
                false,
            );
            it.app = app.map(String::from);
            it.records = Some(n);
            items.push(it);
        }
    }
    let sessions: Vec<String> = [
        "Sessions",
        "Sessions_Encrypted",
        "Current Session",
        "Current Tabs",
        "Last Session",
        "Last Tabs",
    ]
    .iter()
    .map(|s| paths::append(p, s))
    .filter(|s| paths::exists(s))
    .collect();
    if !sessions.is_empty() {
        items.push(session_item(ctx, p, &sessions, app));
    }
    if let Some(c) = cache_item(ctx, p, cache, app, covered) {
        items.push(c);
    }
    thing(ctx, title, p, cache, &history, app, items, false)
}

// ---- Firefox and its relatives

/// Profiles listed in `profiles.ini`.
pub fn gecko_profiles(dir: &str) -> Vec<Profile> {
    let Ok(text) = std::fs::read_to_string(format!("{dir}/profiles.ini")) else {
        return Vec::new();
    };
    let mut out: Vec<Profile> = Vec::new();
    let mut section: Vec<(String, String)> = Vec::new();
    let get =
        |s: &Vec<(String, String)>, k: &str| s.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
    let flush = |section: &mut Vec<(String, String)>, out: &mut Vec<Profile>| {
        let Some(path) = get(section, "Path") else {
            return;
        };
        let full = if get(section, "IsRelative").as_deref() == Some("0") {
            path.clone()
        } else {
            paths::append(dir, &path)
        };
        if paths::exists(&format!("{full}/places.sqlite"))
            || paths::exists(&format!("{full}/cookies.sqlite"))
        {
            out.push(Profile {
                name: get(section, "Name")
                    .unwrap_or_else(|| paths::last_component(&full).to_string()),
                folder: paths::last_component(&full).to_string(),
                path: full,
            });
        }
        section.clear();
    };
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            flush(&mut section, &mut out);
        } else if let Some((k, v)) = t.split_once('=') {
            section.push((k.to_string(), v.to_string()));
        }
    }
    flush(&mut section, &mut out);
    let mut seen: HashSet<String> = HashSet::new();
    out.into_iter()
        .filter(|p| seen.insert(p.path.clone()))
        .collect()
}

/// What Firefox's own Clear History does: visits go, pages go unless bookmarked, and what was
/// derived from them (typed input, page annotations such as downloads, origins).
pub const PLACES_ERASE: [&str; 10] = [
    "DELETE FROM moz_historyvisits",
    "DELETE FROM moz_historyvisits_extra",
    "DELETE FROM moz_inputhistory",
    "DELETE FROM moz_places_metadata",
    "DELETE FROM moz_places_metadata_search_queries",
    "DELETE FROM moz_annos",
    "DELETE FROM moz_places WHERE foreign_count = 0",
    "UPDATE moz_places SET visit_count = 0, last_visit_date = NULL",
    "DELETE FROM moz_places_extra WHERE place_id NOT IN (SELECT id FROM moz_places)",
    "DELETE FROM moz_origins WHERE id NOT IN (SELECT origin_id FROM moz_places)",
];

fn gecko_thing(
    ctx: &RecognizeContext,
    title: &str,
    p: &str,
    cache: &str,
    app: Option<&str>,
    covered: &[String],
) -> Option<Thing> {
    let mut items: Vec<ReclaimItem> = Vec::new();
    let places = format!("{p}/places.sqlite");
    let count =
        |db: &str, table: &str, cond: Option<&str>| foreign_db::count(db, table, cond).unwrap_or(0);
    let n = count(&places, "moz_places", Some("visit_count > 0"));
    if n > 0 {
        let mut it = ReclaimItem::new(
            format!("browser:history:{p}"),
            l("浏览和下载记录", "Browsing and download history"),
            None,
            0,
            None,
            Tier::Erase,
            ReclaimAction::Erase {
                db: places.clone(),
                sql: PLACES_ERASE.iter().map(|s| s.to_string()).collect(),
            },
            None,
            l(
                &format!(
                    "{} 个网址的访问记录，包括下载列表；书签不动",
                    fmt::count(n as i64)
                ),
                &format!(
                    "visits to {} addresses, the downloads list included; bookmarks stay",
                    fmt::count(n as i64)
                ),
            ),
            false,
        );
        it.warnings = vec![l(
            "只清这台 Mac 上的；开了同步的话，其他设备上的不受影响",
            "only on this Mac; with sync on, your other devices keep theirs",
        )];
        it.app = app.map(String::from);
        it.records = Some(n);
        items.push(it);
    }
    let cookies = format!("{p}/cookies.sqlite");
    let n = count(&cookies, "moz_cookies", None);
    if n > 0 {
        let mut it = ReclaimItem::new(
            format!("browser:cookies:{p}"),
            "Cookie",
            None,
            0,
            None,
            Tier::Erase,
            ReclaimAction::Erase {
                db: cookies.clone(),
                sql: vec![foreign_db::delete_all("moz_cookies")],
            },
            None,
            l(
                &format!(
                    "网站存在浏览器里的 {} 个 Cookie，用来记住登录和跟踪访问",
                    fmt::count(n as i64)
                ),
                &format!(
                    "{} cookies websites keep to remember logins and follow visits",
                    fmt::count(n as i64)
                ),
            ),
            false,
        );
        it.warnings = vec![l(
            "清掉后所有网站都要重新登录",
            "signs you out of every website",
        )];
        it.app = app.map(String::from);
        it.records = Some(n);
        items.push(it);
    }
    let forms = format!("{p}/formhistory.sqlite");
    let n = count(&forms, "moz_formhistory", None);
    if n > 0 {
        let mut it = ReclaimItem::new(
            format!("browser:forms:{p}"),
            l("表单自动填充记录", "Autofill form entries"),
            None,
            0,
            None,
            Tier::Erase,
            ReclaimAction::Erase {
                db: forms.clone(),
                sql: vec![foreign_db::delete_all("moz_formhistory")],
            },
            None,
            l(
                &format!(
                    "在网页表单和搜索框里输过的 {} 条内容；保存的密码不动",
                    fmt::count(n as i64)
                ),
                &format!(
                    "{} things typed into web forms and search boxes; saved passwords stay",
                    fmt::count(n as i64)
                ),
            ),
            false,
        );
        it.app = app.map(String::from);
        it.records = Some(n);
        items.push(it);
    }
    let sessions: Vec<String> = ["sessionstore.jsonlz4", "sessionstore-backups"]
        .iter()
        .map(|s| paths::append(p, s))
        .filter(|s| paths::exists(s))
        .collect();
    if !sessions.is_empty() {
        items.push(session_item(ctx, p, &sessions, app));
    }
    if let Some(c) = cache_item(ctx, p, &[cache.to_string()], app, covered) {
        items.push(c);
    }
    thing(
        ctx,
        title,
        p,
        &[cache.to_string()],
        &places,
        app,
        items,
        false,
    )
}

// ---- Safari

fn safari_thing(
    ctx: &RecognizeContext,
    folder: &str,
    caches: &str,
    covered: &[String],
) -> Option<Thing> {
    let bundle = "/Applications/Safari.app";
    let app = paths::exists(bundle).then(|| bundle.to_string());
    let mut items: Vec<ReclaimItem> = Vec::new();
    let cache = [
        format!("{caches}/com.apple.Safari"),
        format!(
            "{}/Library/Containers/com.apple.Safari/Data/Library/Caches",
            ctx.home
        ),
    ];
    if let Some(c) = cache_item(ctx, folder, &cache, app.as_deref(), covered) {
        items.push(c);
    }
    let history = format!("{folder}/History.db");
    let sites = foreign_db::count(&history, "history_items", None);
    if sites.is_some_and(|s| s > 0) || paths::exists(&history) {
        let mut it = ReclaimItem::new(
            format!("browser:history:{folder}"),
            l("浏览记录", "Browsing history"),
            None,
            0,
            None,
            Tier::Guide,
            ReclaimAction::None,
            None,
            l(
                "在 Safari 里清：「历史记录」→「清除历史记录…」。开了 iCloud 里的 Safari 同步，你其他设备上的也会一起清掉",
                "In Safari: History → Clear History…. With Safari in iCloud on, it clears your other devices too",
            ),
            false,
        );
        it.records = sites;
        items.push(it);
        items.push(ReclaimItem::new(
            format!("browser:cookies:{folder}"),
            l("Cookie 和网站数据", "Cookies and website data"),
            None,
            0,
            None,
            Tier::Guide,
            ReclaimAction::None,
            None,
            l(
                "在 Safari 里清：「设置」→「隐私」→「管理网站数据…」→「全部移除」",
                "In Safari: Settings → Privacy → Manage Website Data… → Remove All",
            ),
            false,
        ));
    }
    thing(
        ctx,
        "Safari",
        folder,
        &cache,
        &history,
        app.as_deref(),
        items,
        true,
    )
}

// ---- shared

fn is_dir(p: &str) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_dir())
}

fn session_item(
    ctx: &RecognizeContext,
    p: &str,
    paths_: &[String],
    app: Option<&str>,
) -> ReclaimItem {
    let mut it = ReclaimItem::new(
        format!("browser:sessions:{p}"),
        l("上次打开的标签页", "Last session's tabs"),
        None,
        paths_.iter().map(|s| ctx.size(s)).sum(),
        None,
        Tier::Erase,
        ReclaimAction::DeleteAll {
            paths: paths_.to_vec(),
        },
        None,
        l(
            "浏览器用来恢复上次的窗口、标签页和最近关闭的标签页",
            "what the browser uses to reopen your last windows, tabs and recently closed tabs",
        ),
        false,
    );
    it.warnings = vec![l(
        "下次打开浏览器不会再恢复上次的标签页",
        "the browser won't reopen your last tabs",
    )];
    it.app = app.map(String::from);
    it
}

/// The cache folders that exist (in the index), aren't privacy-guarded and aren't offered elsewhere.
fn cache_item(
    ctx: &RecognizeContext,
    p: &str,
    paths_: &[String],
    app: Option<&str>,
    covered: &[String],
) -> Option<ReclaimItem> {
    let tree = ctx.tree;
    let found: Vec<&String> = paths_
        .iter()
        .filter(|c| {
            !ctx.is_off_limits(c)
                && !covered
                    .iter()
                    .any(|o| **c == **o || c.starts_with(&format!("{o}/")))
                && tree.find(c).is_some_and(|n| tree.size(n) > 0)
        })
        .collect();
    let bytes: u64 = found.iter().map(|c| ctx.size(c)).sum();
    if bytes < 1_000_000 {
        return None;
    }
    let shared: u64 = found
        .iter()
        .map(|c| tree.find(c).map_or(0, |n| tree.node(n).t_shared()))
        .sum();
    let mut it = ReclaimItem::new(
        format!("browser:cache:{p}"),
        l("缓存", "Cache"),
        None,
        bytes,
        Some(bytes - shared),
        Tier::Regenerable,
        ReclaimAction::DeleteAll {
            paths: found.into_iter().cloned().collect(),
        },
        Some(l("浏览网页时会重新下载", "downloaded again as you browse")),
        l(
            "网页的图片、脚本和离线缓存；登录状态和设置都不受影响",
            "images, scripts and offline caches of web pages; logins and settings stay",
        ),
        false,
    );
    it.app = app.map(String::from);
    it.estimate_is_lower_bound = shared > 0;
    Some(it)
}

#[allow(clippy::too_many_arguments)]
fn thing(
    ctx: &RecognizeContext,
    title: &str,
    p: &str,
    cache: &[String],
    last_used: &str,
    app: Option<&str>,
    items: Vec<ReclaimItem>,
    built_in: bool,
) -> Option<Thing> {
    if items.is_empty() {
        return None;
    }
    let used = std::fs::metadata(last_used)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs_f64());
    let bytes: u64 = std::iter::once(p.to_string())
        .chain(
            cache
                .iter()
                .filter(|c| !c.starts_with(&format!("{p}/")) && !ctx.is_off_limits(c))
                .cloned(),
        )
        .map(|c| ctx.size(&c))
        .sum();
    let gone = app.is_none() && !built_in;
    let mut t = Thing::new(
        format!("browser:{p}"),
        ThingKind::Browser,
        title,
        Some(p.to_string()),
        bytes,
    );
    t.last_active = used;
    if gone {
        t.detail = Some(l(
            "应用已经删掉，这些是它留下的",
            "the app is gone; this is what it left",
        ));
    }
    t.items = items
        .into_iter()
        .map(|mut i| {
            i.app = app.map(String::from);
            i
        })
        .collect();
    Some(t)
}
