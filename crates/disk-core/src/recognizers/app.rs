//! Installed apps and the data they keep in ~/Library. Each app can be uninstalled (the app
//! and all its data go to the Trash) or kept, deleting only what it rebuilds itself: caches,
//! logs and saved window state. Nothing is preselected.
//!
//! Data is matched to an app by bundle id: `com.tinyspeck.slackmacgap`, and names that extend
//! it such as `….ShipIt` or an extension's `….FinderSync`, which go to the app with the longest
//! matching id. In Application Support, Caches and Logs a folder named exactly like the app
//! counts too, unless the name is generic or two apps share it.

use std::collections::{HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use objc2_foundation::{NSFileManager, NSString};

use crate::fmt::{self, l};
use crate::insights;
use crate::model::{ReclaimAction, ReclaimItem, RecognizeContext, Thing, ThingKind, Tier};
use crate::paths;
use crate::sys;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub path: String,
    pub id: String,
    /// As Finder shows it.
    pub name: String,
    /// Names its folders may use: the file name and `CFBundleName`.
    pub folder_names: Vec<String>,
    pub app_store: bool,
    /// Can be moved without an administrator's password.
    pub movable: bool,
}

/// One of an app's folders or files in ~/Library.
struct Place {
    path: String,
    bytes: u64,
    cache: bool,
    /// Inside another of the app's places (an Electron cache inside Application Support).
    inside: bool,
}

const SELF_ID: &str = "com.broom.Broom";

/// Folder names too generic to belong to one app.
const GENERIC_NAMES: &[&str] = &[
    "google",
    "microsoft",
    "adobe",
    "apple",
    "python",
    "java",
    "electron",
    "code",
    "helper",
    "settings",
    "preferences",
    "updater",
    "installer",
    "uninstaller",
    "launcher",
    "setup",
    "default",
    "data",
    "cache",
    "logs",
];

/// Where Electron and Chromium apps keep caches inside their Application Support folder.
const INNER_CACHES: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "GrShaderCache",
    "ShaderCache",
    "CachedData",
    "Service Worker/CacheStorage",
    "Service Worker/ScriptCache",
    "logs",
];

/// Where apps put components for every user, which uninstalling here leaves alone: the default
/// for `AppRecognizer::recognize`'s `system_folders`, which an empty list selects too.
pub const SYSTEM_FOLDERS: [&str; 3] = [
    "/Library/LaunchDaemons",
    "/Library/LaunchAgents",
    "/Library/PrivilegedHelperTools",
];

/// Homebrew's record of the apps it installed: the default for `AppRecognizer::recognize`'s
/// `caskrooms`, which an empty list selects too.
pub const CASKROOMS: [&str; 2] = ["/opt/homebrew/Caskroom", "/usr/local/Caskroom"];

pub struct AppRecognizer;

impl AppRecognizer {
    /// On an app that belongs to the system. The app leaves it out once its helper is on.
    pub fn password_warning() -> String {
        l(
            "移到废纸篓时，访达会要管理员密码",
            "Finder will ask for an administrator password to move it to the Trash",
        )
    }

    /// - `app_folders`: where apps are installed; default /Applications and ~/Applications (and one folder down).
    /// - `library`: the Library folder their data is in; default ~/Library.
    /// - `system_folders`: where apps put components for every user, which uninstalling here leaves alone.
    /// - `caskrooms`: Homebrew's record of the apps it installed.
    pub fn recognize(
        ctx: &RecognizeContext,
        app_folders: Option<&[String]>,
        library: Option<&str>,
        system_folders: &[&str],
        caskrooms: &[&str],
    ) -> Vec<Thing> {
        let default_folders = [
            "/Applications".to_string(),
            format!("{}/Applications", ctx.home),
        ];
        let apps = Self::installed(app_folders.unwrap_or(&default_folders));
        Self::recognize_with_installed(ctx, &apps, library, system_folders, caskrooms)
    }

    pub fn recognize_with_installed(
        ctx: &RecognizeContext,
        apps: &[App],
        library: Option<&str>,
        system_folders: &[&str],
        caskrooms: &[&str],
    ) -> Vec<Thing> {
        if apps.is_empty() {
            return Vec::new();
        }
        let home_library = format!("{}/Library", ctx.home);
        let places = Self::data(apps, ctx, library.unwrap_or(&home_library));
        let mut system: Vec<(String, String)> = Vec::new();
        for folder in or_default(system_folders, &SYSTEM_FOLDERS) {
            for name in list_dir(folder).unwrap_or_default() {
                let low = name.to_lowercase();
                system.push((name, low));
            }
        }
        let casks = Self::cask_apps(or_default(caskrooms, &CASKROOMS));
        let mut vendors: HashMap<String, usize> = HashMap::new();
        for a in apps {
            if let Some(v) = Self::vendor(&a.id) {
                *vendors.entry(v).or_default() += 1;
            }
        }

        apps.iter()
            .enumerate()
            .map(|(i, app)| {
                let own = &places[i];
                let top: Vec<&Place> = own.iter().filter(|p| !p.inside).collect();
                let caches: Vec<&Place> = own.iter().filter(|p| p.cache).collect();
                let app_bytes = ctx.size(&app.path);
                let data_bytes: u64 = top.iter().map(|p| p.bytes).sum();
                let cache_bytes: u64 = caches.iter().map(|p| p.bytes).sum();
                let file = paths::last_component(&app.path);

                let mut warnings: Vec<String> = Vec::new();
                if !app.movable {
                    warnings.push(Self::password_warning());
                }
                // Components for every user (daemons, privileged helpers): named after the app, or
                // after its developer when no other installed app comes from them.
                let low = app.id.to_lowercase();
                let unique_vendor_prefix = Self::vendor(&app.id)
                    .filter(|v| vendors.get(v) == Some(&1))
                    .map(|v| format!("{v}."));
                let parts: Vec<&str> = system
                    .iter()
                    .filter(|(_, k)| {
                        k.starts_with(&low)
                            || unique_vendor_prefix
                                .as_ref()
                                .is_some_and(|vp| k.starts_with(vp))
                    })
                    .map(|(n, _)| n.as_str())
                    .collect();
                if !parts.is_empty() {
                    let names = parts.iter().take(2).cloned().collect::<Vec<_>>().join(&l("、", ", ")) + if parts.len() > 2 { "…" } else { "" };
                    warnings.push(l(
                        &format!("它在系统里还装了组件（{names}），这里卸载不会动它们；有自带的卸载程序的话最好用它"),
                        &format!("It installed system components ({names}) that uninstalling here leaves in place; use its own uninstaller if it has one"),
                    ));
                }
                if let Some(token) = casks.get(file) {
                    warnings.push(l(
                        &format!("用 Homebrew 装的：卸载后再运行 brew uninstall --cask {token}，Homebrew 才会忘掉它，命令行链接也会删掉"),
                        &format!("Installed with Homebrew: run brew uninstall --cask {token} afterwards so Homebrew forgets it and removes its command-line links"),
                    ));
                }
                if app.path.contains("/Applications/Setapp/") {
                    warnings.push(l("Setapp 管理的应用：在 Setapp 里卸载更好，不然它可能会再装回来", "Managed by Setapp: uninstall it there, or Setapp may install it again"));
                }
                let restore = if app.app_store {
                    l("从 App Store 重新安装；数据可以从废纸篓放回", "reinstall from the App Store; put the data back from the Trash")
                } else if let Some(token) = casks.get(file) {
                    format!("brew install --cask {token}")
                } else {
                    l("从废纸篓放回", "put back from the Trash")
                };
                let reason = if top.is_empty() {
                    l("应用移到废纸篓；资源库里没找到它的数据", "the app goes to the Trash; none of its data was found in your Library")
                } else {
                    l(
                        &format!("应用 {}，连同资源库里 {} 处数据 {}，一起移到废纸篓", fmt::bytes(app_bytes), top.len(), fmt::bytes(data_bytes)),
                        &format!(
                            "the app ({}) and its data in {} places in your Library ({}) go to the Trash",
                            fmt::bytes(app_bytes),
                            top.len(),
                            fmt::bytes(data_bytes)
                        ),
                    )
                };
                let mut actions: Vec<ReclaimAction> = vec![ReclaimAction::Trash { path: app.path.clone() }];
                actions.extend(top.iter().map(|p| ReclaimAction::Trash { path: p.path.clone() }));
                let mut uninstall = ReclaimItem::new(
                    format!("apps:uninstall:{}", app.path),
                    l(&format!("卸载 {}", app.name), &format!("Uninstall {}", app.name)),
                    Some(app.path.clone()),
                    app_bytes + data_bytes,
                    None,
                    Tier::Yours,
                    ReclaimAction::Compound { actions },
                    Some(restore),
                    reason,
                    false,
                );
                uninstall.warnings = warnings;
                uninstall.app = Some(app.path.clone());
                let mut items = vec![uninstall];
                if cache_bytes >= 1_000_000 {
                    let mut c = ReclaimItem::new(
                        format!("apps:caches:{}", app.path),
                        l(&format!("{} 的缓存", app.name), &format!("{} caches", app.name)),
                        None,
                        cache_bytes,
                        None,
                        Tier::Regenerable,
                        ReclaimAction::DeleteAll { paths: caches.iter().map(|p| p.path.clone()).collect() },
                        Some(l("应用下次打开时会重建", "rebuilt when the app next runs")),
                        l(
                            "缓存、日志和窗口状态，删掉后应用会自己重建；应用和你的数据都留着",
                            "caches, logs and saved window state, which the app rebuilds; the app and your data stay",
                        ),
                        false,
                    );
                    c.app = Some(app.path.clone());
                    items[0].covers = vec![c.id.clone()];
                    items.push(c);
                }
                let opened = last_opened(&app.path);
                let idle = ctx.days_since(opened).filter(|d| *d >= 90);
                Thing {
                    id: format!("apps:{}", app.path),
                    kind: ThingKind::App,
                    title: app.name.clone(),
                    path: Some(app.path.clone()),
                    bytes: app_bytes + data_bytes,
                    last_active: opened,
                    activity_source: None,
                    detail: idle.map(|d| l(&format!("{d} 天没打开"), &format!("unused for {d} days"))),
                    items,
                }
            })
            .collect()
    }

    // MARK: apps

    /// The apps in `folders` and in their subfolders (vendor folders such as "Adobe Photoshop"),
    /// except Utilities, symlinks, apps macOS protects, and Broom itself.
    pub fn installed(folders: &[String]) -> Vec<App> {
        let mut out: Vec<App> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut add = |path: String| {
            if !seen.contains(&path) {
                seen.insert(path.clone());
                if let Some(a) = Self::read(&path) {
                    out.push(a);
                }
            }
        };
        for folder in folders {
            let Some(mut names) = list_dir(folder) else {
                continue;
            };
            names.sort();
            for n in names
                .iter()
                .map(String::as_str)
                .filter(|n| !n.starts_with('.'))
            {
                let p = format!("{folder}/{n}");
                if n.ends_with(".app") {
                    add(p);
                    continue;
                }
                if n == "Utilities" || !is_dir(&p) {
                    continue;
                }
                let Some(mut inner) = list_dir(&p) else {
                    continue;
                };
                inner.sort();
                for m in inner
                    .iter()
                    .map(String::as_str)
                    .filter(|m| m.ends_with(".app") && !m.starts_with('.'))
                {
                    add(format!("{p}/{m}"));
                }
            }
        }
        out
    }

    fn read(path: &str) -> Option<App> {
        let st = std::fs::symlink_metadata(path).ok()?;
        // Symlinks (Safari in /Applications is one) and anything System Integrity Protection guards are left out.
        if !st.file_type().is_dir() || crate::guards::is_restricted(path) {
            return None;
        }
        // iPhone and iPad apps keep their Info.plist in a wrapper.
        let info = [
            format!("{path}/Contents/Info.plist"),
            format!("{path}/WrappedBundle/Info.plist"),
        ]
        .iter()
        .find_map(|p| {
            crate::plist_util::load(Path::new(p))
                .filter(|v| matches!(v, crate::plist_util::Plist::Dict(_)))
        })?;
        let id = info.get("CFBundleIdentifier")?.as_str()?;
        if id.is_empty() || id == SELF_ID {
            return None;
        }
        let file = paths::last_component(path);
        let file = match file.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => stem,
            _ => file,
        };
        let mut names = vec![file.to_string()];
        if let Some(n) = info.get("CFBundleName").and_then(|v| v.as_str())
            && !n.is_empty()
            && n != file
        {
            names.push(n.to_string());
        }
        let mut shown = display_name(path);
        if let Some(s) = shown.strip_suffix(".app") {
            shown = s.to_string();
        }
        let parent = paths::deleting_last(path);
        Some(App {
            path: path.to_string(),
            id: id.to_string(),
            name: if shown.is_empty() {
                file.to_string()
            } else {
                shown
            },
            folder_names: names,
            app_store: paths::exists(&format!("{path}/Contents/_MASReceipt"))
                || paths::exists(&format!("{path}/Wrapper")),
            movable: writable(path) && writable(&parent),
        })
    }

    /// "com.vendor" for "com.vendor.app"; None for ids too short to have a vendor part.
    fn vendor(id: &str) -> Option<String> {
        let lower = id.to_lowercase();
        let p: Vec<&str> = lower.split('.').filter(|s| !s.is_empty()).collect();
        (p.len() >= 3).then(|| p[..2].join("."))
    }

    // MARK: data

    /// Each app's places in `library`, in the order of `apps`. A place belongs to one app at most.
    fn data(apps: &[App], ctx: &RecognizeContext, library: &str) -> Vec<Vec<Place>> {
        let tree = ctx.tree;
        let mut by_id: HashMap<String, usize> = HashMap::new();
        for (i, a) in apps.iter().enumerate() {
            by_id.entry(a.id.to_lowercase()).or_insert(i);
        }
        let mut by_name: HashMap<String, usize> = HashMap::new();
        let mut shared: HashSet<String> = HashSet::new();
        for (i, a) in apps.iter().enumerate() {
            let names: HashSet<String> = a.folder_names.iter().map(|n| n.to_lowercase()).collect();
            for n in names {
                if n.chars().count() >= 3 && !GENERIC_NAMES.contains(&n.as_str()) {
                    match by_name.get(&n) {
                        Some(&j) if j != i => {
                            shared.insert(n);
                        }
                        _ => {
                            by_name.insert(n, i);
                        }
                    }
                }
            }
        }
        for n in shared {
            by_name.remove(&n);
        }

        struct Entry {
            name: String,
            path: String,
            bytes: u64,
        }
        // Folders, from the index: no disk reads, and privacy-protected ones are simply absent.
        let folders = |rel: &str| -> Vec<Entry> {
            let base = format!("{library}/{rel}");
            if ctx.is_off_limits(&base) {
                return Vec::new();
            }
            let Some(node) = tree.find(&base) else {
                return Vec::new();
            };
            tree.children(node)
                .iter()
                .filter(|&&c| tree.is_dir(c) && !tree.is_detached(c))
                .map(|&c| Entry {
                    name: tree.name(c).to_string(),
                    path: tree.path(c),
                    bytes: tree.size(c),
                })
                .collect()
        };
        // Small files, which the index leaves out: preferences, cookies, launch agents.
        let files = |rel: &str, suffix: &str| -> Vec<Entry> {
            let base = format!("{library}/{rel}");
            if ctx.is_off_limits(&base) {
                return Vec::new();
            }
            let Some(names) = list_dir(&base) else {
                return Vec::new();
            };
            names
                .iter()
                .filter(|n| n.ends_with(suffix))
                .filter_map(|n| {
                    let p = format!("{base}/{n}");
                    let st = std::fs::symlink_metadata(&p).ok()?;
                    (st.mode() & libc::S_IFMT as u32 == libc::S_IFREG as u32).then(|| Entry {
                        name: n.clone(),
                        path: p,
                        bytes: st.blocks() * 512,
                    })
                })
                .collect()
        };

        let mut http = folders("HTTPStorages");
        http.extend(files("HTTPStorages", ".binarycookies"));
        // (entries, key from name, matched by app name too, cache)
        type Source = (Vec<Entry>, fn(&str) -> &str, bool, bool);
        let sources: [Source; 11] = [
            (folders("Caches"), name_key, true, true),
            (folders("Logs"), name_key, true, true),
            (
                folders("Saved Application State"),
                saved_state_key,
                false,
                true,
            ),
            (folders("Application Support"), name_key, true, false),
            (folders("Containers"), name_key, false, false),
            (folders("Group Containers"), group_key, false, false),
            (http, binarycookies_key, false, false),
            (folders("WebKit"), name_key, false, false),
            (files("Preferences", ".plist"), plist_key, false, false),
            (
                files("Cookies", ".binarycookies"),
                binarycookies_key,
                false,
                false,
            ),
            (files("LaunchAgents", ".plist"), plist_key, false, false),
        ];
        let mut out: Vec<Vec<Place>> = (0..apps.len()).map(|_| Vec::new()).collect();
        for (entries, key, by_app_name, cache) in sources {
            for e in &entries {
                // The app whose id is `key`, or the longest id `key` extends (`com.a.app.helper` → `com.a.app`).
                let owner = owner(&by_id, key(&e.name)).or_else(|| {
                    by_app_name
                        .then(|| by_name.get(&e.name.to_lowercase()).copied())
                        .flatten()
                });
                let Some(i) = owner else { continue };
                out[i].push(Place {
                    path: e.path.clone(),
                    bytes: e.bytes,
                    cache,
                    inside: false,
                });
                if cache {
                    continue;
                }
                // Caches inside the app's own data: Electron's in Application Support, a sandboxed app's in its container.
                let inner: &[&str] = if e.path.contains("/Containers/") {
                    &["Data/Library/Caches"]
                } else {
                    INNER_CACHES
                };
                for rel in inner {
                    let p = format!("{}/{}", e.path, rel);
                    if let Some(n) = tree.find(&p)
                        && tree.is_dir(n)
                        && tree.size(n) > 0
                    {
                        out[i].push(Place {
                            path: p,
                            bytes: tree.size(n),
                            cache: true,
                            inside: true,
                        });
                    }
                }
            }
        }
        out
    }

    /// App file names Homebrew installed, mapped to their cask: "Godot.app" → "godot".
    fn cask_apps(caskrooms: &[&str]) -> HashMap<String, String> {
        let mut out: HashMap<String, String> = HashMap::new();
        for room in caskrooms {
            for token in list_dir(room).unwrap_or_default() {
                let Ok(d) = std::fs::read(format!("{room}/{token}/.metadata/INSTALL_RECEIPT.json"))
                else {
                    continue;
                };
                let Ok(j) = serde_json::from_slice::<serde_json::Value>(&d) else {
                    continue;
                };
                let Some(arts) = j
                    .get("uninstall_artifacts")
                    .and_then(|v| v.as_array())
                    .filter(|a| a.iter().all(|x| x.is_object()))
                else {
                    continue;
                };
                for a in arts {
                    for v in a
                        .get("app")
                        .and_then(|v| v.as_array())
                        .into_iter()
                        .flatten()
                    {
                        if let Some(s) = v.as_str() {
                            out.insert(paths::last_component(s).to_string(), token.clone());
                        }
                    }
                }
            }
        }
        out
    }
}

/// The app whose id is `key`, or the longest id `key` extends (`com.a.app.helper` → `com.a.app`).
fn owner(by_id: &HashMap<String, usize>, key: &str) -> Option<usize> {
    let mut k = key.to_lowercase();
    if let Some(i) = by_id.get(k.as_str()) {
        return Some(*i);
    }
    while let Some(dot) = k.rfind('.') {
        k.truncate(dot);
        // an app's id, never just a vendor's
        if k.split('.').filter(|s| !s.is_empty()).count() < 3 {
            return None;
        }
        if let Some(i) = by_id.get(k.as_str()) {
            return Some(*i);
        }
    }
    None
}

fn name_key(n: &str) -> &str {
    n
}

fn strip<'a>(s: &'a str, suffix: &str) -> &'a str {
    s.strip_suffix(suffix).unwrap_or(s)
}

fn saved_state_key(n: &str) -> &str {
    strip(n, ".savedState")
}

fn binarycookies_key(n: &str) -> &str {
    strip(n, ".binarycookies")
}

fn plist_key(n: &str) -> &str {
    strip(n, ".plist")
}

/// Group containers are named "<team id>.<bundle id>" or "group.<bundle id>".
fn group_key(n: &str) -> &str {
    if let Some(rest) = n.strip_prefix("group.") {
        return rest;
    }
    if let Some((team, rest)) = n.split_once('.')
        && team.len() == 10
        && team
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return rest;
    }
    n
}

/// Names in a folder, as `FileManager.contentsOfDirectory(atPath:)` lists them.
fn list_dir(folder: &str) -> Option<Vec<String>> {
    let rd = std::fs::read_dir(folder).ok()?;
    Some(
        rd.flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
    )
}

fn is_dir(p: &str) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|st| st.file_type().is_dir())
}

/// As Finder shows it: the bundle's localized name.
fn display_name(path: &str) -> String {
    objc2::rc::autoreleasepool(|_| {
        NSFileManager::defaultManager()
            .displayNameAtPath(&NSString::from_str(path))
            .to_string()
    })
}

/// When the app was last opened: the date Finder and the Dock record on it, or Spotlight's.
fn last_opened(path: &str) -> Option<f64> {
    let cs = sys::cs(path)?;
    // SAFETY: getxattr writes at most the size it is given into our struct.
    let mut ts: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: plain getxattr call on valid C strings.
    let n = unsafe {
        libc::getxattr(
            cs.as_ptr(),
            c"com.apple.lastuseddate#PS".as_ptr(),
            &mut ts as *mut libc::timespec as *mut libc::c_void,
            std::mem::size_of::<libc::timespec>(),
            0,
            0,
        )
    };
    let xattr = (n >= std::mem::size_of::<libc::c_int>() as isize && ts.tv_sec > 0)
        .then_some(ts.tv_sec as f64);
    let spotlight = insights::spotlight_last_used(path);
    [xattr, spotlight].into_iter().flatten().reduce(f64::max)
}

/// `access(path, W_OK) == 0`.
fn writable(path: &str) -> bool {
    // SAFETY: plain access(2) call on a valid C string.
    sys::cs(path).is_some_and(|p| unsafe { libc::access(p.as_ptr(), libc::W_OK) == 0 })
}

/// A list a caller left empty stands for the default, as an omitted argument does.
fn or_default<'a>(given: &'a [&'a str], default: &'a [&'a str]) -> &'a [&'a str] {
    if given.is_empty() { default } else { given }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::guards::Program;
    use crate::insights::ActivityIndex;
    use crate::model::Report;
    use crate::reclaim::{Executor, Status};
    use crate::recognizers::dev_cache::fx::{Fixture, Running};

    /// An app bundle with an Info.plist and a binary big enough to show in the index.
    fn app(f: &Fixture, rel: &str, id: &str, name: Option<&str>) {
        let mut plist = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>",
        );
        plist.push_str(&format!(
            "<key>CFBundleIdentifier</key><string>{id}</string>"
        ));
        if let Some(name) = name {
            plist.push_str(&format!("<key>CFBundleName</key><string>{name}</string>"));
        }
        plist.push_str("</dict></plist>");
        f.file(&format!("{rel}/Contents/Info.plist"), 0, Some(&plist))
            .unwrap();
        f.file(&format!("{rel}/Contents/MacOS/bin"), 2, None)
            .unwrap();
    }

    fn paths_of(action: &ReclaimAction) -> HashSet<String> {
        action.paths().into_iter().map(str::to_string).collect()
    }

    #[test]
    fn apps_and_their_data() {
        let f = Fixture::new("apps");
        app(&f, "Applications/Foo.app", "com.example.foo", None);
        app(&f, "Applications/Foo Pro.app", "com.example.foo.pro", None); // extends Foo's id: gets its own data
        app(&f, "Applications/Vendor/Baz.app", "org.other.baz", None); // a vendor folder
        app(
            &f,
            "Applications/Utilities/Qux.app",
            "com.example.qux",
            None,
        ); // left out
        app(&f, "Applications/Broom.app", "com.broom.Broom", None);
        std::os::unix::fs::symlink(
            f.path("Applications/Foo.app"),
            f.path("Applications/Link.app"),
        )
        .unwrap();
        let lib = |rel: &str| f.path(&format!("Library/{rel}"));
        f.file("Library/Caches/com.example.foo/blob", 2, None)
            .unwrap();
        f.file("Library/Caches/com.example.foo.ShipIt/update", 1, None)
            .unwrap();
        f.file("Library/Caches/com.example.foo.pro/blob", 1, None)
            .unwrap();
        f.file("Library/Caches/com.example/shared", 1, None)
            .unwrap(); // the vendor's, not Foo's
        f.file("Library/Logs/Foo/today.log", 0, Some("log"))
            .unwrap();
        f.file(
            "Library/Saved Application State/com.example.foo.savedState/windows.plist",
            0,
            Some("w"),
        )
        .unwrap();
        f.file("Library/Application Support/Foo/Cache/data_0", 1, None)
            .unwrap();
        f.file("Library/Application Support/Foo/notes.db", 1, None)
            .unwrap();
        f.file(
            "Library/Application Support/Code/settings.json",
            0,
            Some("{}"),
        )
        .unwrap(); // too generic for anyone
        f.file(
            "Library/Containers/com.example.foo.Extension/Data/Library/Caches/x",
            1,
            None,
        )
        .unwrap();
        f.file(
            "Library/Group Containers/ABCDE12345.com.example.foo/shared.db",
            0,
            Some("db"),
        )
        .unwrap();
        f.file("Library/Preferences/com.example.foo.plist", 0, Some("p"))
            .unwrap();
        f.file("Library/Preferences/com.example.plist", 0, Some("p"))
            .unwrap();
        f.file(
            "Caskroom/foo/.metadata/INSTALL_RECEIPT.json",
            0,
            Some(r#"{"uninstall_artifacts":[{"app":["Foo.app"]}]}"#),
        )
        .unwrap();
        f.file("System/com.example.foo.helper.plist", 0, Some(""))
            .unwrap();
        f.file("System/org.other.daemon.plist", 0, Some(""))
            .unwrap(); // Baz's developer has no other app here
        f.file("System/com.example.updater.plist", 0, Some(""))
            .unwrap(); // shared by two apps' developer: nobody's

        let tree = f.scan();
        let activity = ActivityIndex::new();
        let ctx = RecognizeContext::new(&tree, &activity, fmt::now(), 30, paths::home_dir());
        let (apps, library, system, caskroom) = (
            f.path("Applications"),
            f.path("Library"),
            f.path("System"),
            f.path("Caskroom"),
        );
        let things = AppRecognizer::recognize(
            &ctx,
            Some(&[apps]),
            Some(&library),
            &[system.as_str()],
            &[caskroom.as_str()],
        );
        assert_eq!(
            things
                .iter()
                .map(|t| t.title.clone())
                .collect::<HashSet<_>>(),
            HashSet::from(["Foo".to_string(), "Foo Pro".to_string(), "Baz".to_string()])
        );
        assert!(
            things
                .iter()
                .all(|t| t.kind == ThingKind::App && t.items.iter().all(|i| !i.preselected))
        );

        let foo_app = f.path("Applications/Foo.app");
        let foo = things.iter().find(|t| t.title == "Foo").unwrap();
        let uninstall = &foo.items[0];
        assert!(
            uninstall.tier == Tier::Yours
                && uninstall.action.is_trash_only()
                && uninstall.app.as_deref() == Some(foo_app.as_str())
        );
        assert_eq!(
            paths_of(&uninstall.action),
            HashSet::from([
                foo_app.clone(),
                lib("Caches/com.example.foo"),
                lib("Caches/com.example.foo.ShipIt"),
                lib("Logs/Foo"),
                lib("Saved Application State/com.example.foo.savedState"),
                lib("Application Support/Foo"),
                lib("Containers/com.example.foo.Extension"),
                lib("Group Containers/ABCDE12345.com.example.foo"),
                lib("Preferences/com.example.foo.plist"),
            ])
        );
        let ReclaimAction::Compound { actions } = &uninstall.action else {
            panic!("uninstall is a list of moves to the Trash")
        };
        // the app goes first: if it can't move, nothing else does
        assert_eq!(
            actions.first(),
            Some(&ReclaimAction::Trash {
                path: foo_app.clone()
            })
        );
        let caches = foo.items.last().unwrap();
        assert!(caches.tier == Tier::Regenerable && uninstall.covers == vec![caches.id.clone()]);
        assert_eq!(
            paths_of(&caches.action),
            HashSet::from([
                lib("Caches/com.example.foo"),
                lib("Caches/com.example.foo.ShipIt"),
                lib("Logs/Foo"),
                lib("Saved Application State/com.example.foo.savedState"),
                lib("Application Support/Foo/Cache"),
                lib("Containers/com.example.foo.Extension/Data/Library/Caches"),
            ])
        );
        assert!(
            uninstall
                .warnings
                .iter()
                .any(|w| w.contains("brew uninstall --cask foo"))
                && uninstall.restore.as_deref() == Some("brew install --cask foo")
        );
        assert!(
            uninstall
                .warnings
                .iter()
                .any(|w| w.contains("com.example.foo.helper.plist") && !w.contains("updater"))
        );
        assert!(foo.bytes >= 8_000_000 && foo.reclaimable() == uninstall.estimate);

        let pro = things.iter().find(|t| t.title == "Foo Pro").unwrap();
        assert_eq!(
            paths_of(&pro.items[0].action),
            HashSet::from([
                f.path("Applications/Foo Pro.app"),
                lib("Caches/com.example.foo.pro")
            ])
        );
        let baz = things.iter().find(|t| t.title == "Baz").unwrap();
        assert_eq!(baz.items.len(), 1); // no caches to offer
        assert!(
            baz.items[0]
                .warnings
                .iter()
                .any(|w| w.contains("org.other.daemon.plist"))
        );
    }

    /// Nothing of a running app is touched; quit, its caches go, the app stays.
    #[test]
    fn running_apps_are_left_alone() {
        let f = Fixture::new("running_app");
        let bundle = f.path("Apps/Runner.app");
        app(&f, "Apps/Runner.app", "com.example.runner", None);
        f.file("Library/Caches/com.example.runner/blob", 1, None)
            .unwrap();
        let mut caches = ReclaimItem::new(
            "c",
            "caches",
            None,
            1,
            None,
            Tier::Regenerable,
            ReclaimAction::DeleteAll {
                paths: vec![
                    f.path("Library/Caches/com.example.runner"),
                    f.path("Library/Logs/gone"),
                ],
            },
            None,
            "",
            false,
        );
        caches.app = Some(bundle.clone());
        let runner = Running::spawn(
            f.running_program("Apps/Runner.app/Contents/Resources/helper")
                .unwrap(),
        );
        let pid = runner.pid();
        let outcomes = Executor::new(None, |_: &str| {}).run(std::slice::from_ref(&caches));
        drop(runner);
        let o = &outcomes[0];
        assert!(
            o.status == Status::Skipped
                && o.message.contains("Runner")
                && o.message.contains(&format!("PID {pid}")),
            "{}",
            o.message
        );
        assert!(paths::exists(
            &f.path("Library/Caches/com.example.runner/blob")
        ));
        // A copy macOS runs from elsewhere (App Translocation) counts too.
        let moved = [Program {
            pid: 9,
            command:
                "/private/var/folders/x/AppTranslocation/ABC/d/Runner.app/Contents/MacOS/Runner"
                    .to_string(),
            uid: 0,
        }];
        assert_eq!(
            crate::guards::program_in_app(&bundle, &moved).map(|p| p.pid),
            Some(9)
        );

        // Changed just now: goes, and the folder that vanished meanwhile doesn't stop it.
        let done = Executor::new(None, |_: &str| {}).run(std::slice::from_ref(&caches));
        assert_eq!(done[0].status, Status::Done, "{}", done[0].message);
        assert!(!paths::exists(&f.path("Library/Caches/com.example.runner")));
        assert!(paths::exists(&format!("{bundle}/Contents/MacOS/bin")));
    }

    /// An app that was removed since the scan is reported, and its data stays.
    #[test]
    fn an_app_that_is_gone_is_reported() {
        let f = Fixture::new("gone_app");
        let bundle = f.path("Apps/Fresh.app");
        app(&f, "Apps/Fresh.app", "com.example.fresh", None);
        f.file("Library/Application Support/Fresh/state.db", 1, None)
            .unwrap();
        // A delete stands in for the Trash here, so the test leaves nothing in your Trash.
        let mut item = ReclaimItem::new(
            "u",
            "data",
            Some(bundle.clone()),
            1,
            None,
            Tier::Yours,
            ReclaimAction::DeleteAll {
                paths: vec![f.path("Library/Application Support/Fresh")],
            },
            None,
            "",
            false,
        );
        item.app = Some(bundle.clone());
        assert_eq!(
            Executor::new(None, |_: &str| {}).run(std::slice::from_ref(&item))[0].status,
            Status::Done
        );
        // The app itself gone: reported, not quietly half-done.
        std::fs::remove_dir_all(&bundle).unwrap();
        f.file("Library/Application Support/Fresh/state.db", 1, None)
            .unwrap();
        let gone = Executor::new(None, |_: &str| {}).run(std::slice::from_ref(&item));
        assert_eq!(gone[0].status, Status::Skipped);
        assert!(paths::exists(
            &f.path("Library/Application Support/Fresh/state.db")
        ));
    }

    #[test]
    fn shared_folders_are_protected() {
        let h = paths::home_dir();
        for p in [
            "/Applications".to_string(),
            format!("{h}/Applications"),
            format!("{h}/Library/Caches"),
            format!("{h}/Library/Containers"),
            format!("{h}/Library/Application Support/"),
            "/Library/LaunchDaemons/com.x.plist".to_string(),
            "/Applications/Utilities/Terminal.app".to_string(),
        ] {
            assert!(crate::guards::is_denied(&p), "{p}");
        }
        assert!(!crate::guards::is_denied(&format!(
            "{h}/Library/Caches/com.example.foo"
        )));
        assert!(!crate::guards::is_denied("/Applications/Foo.app"));
        assert!(
            ReclaimAction::Compound {
                actions: vec![
                    ReclaimAction::Trash { path: "/a".into() },
                    ReclaimAction::Trash { path: "/b".into() }
                ]
            }
            .is_trash_only()
        );
        assert!(
            !ReclaimAction::Compound {
                actions: vec![
                    ReclaimAction::Trash { path: "/a".into() },
                    ReclaimAction::Delete { path: "/b".into() }
                ]
            }
            .is_trash_only()
        );
    }

    /// The app rewrites a saved report whose language isn't the one it now shows.
    #[test]
    fn reports_remember_their_language() {
        let r = Report::new(fmt::now(), 1, 1, 0, Vec::new());
        assert_eq!(r.language.as_deref(), Some(fmt::language()));
        let enc = serde_json::to_string(&r).unwrap();
        let dec: Report = serde_json::from_str(&enc).unwrap();
        assert_eq!(dec.language.as_deref(), Some(fmt::language()));
        // Reports saved before the tag existed still load, with no language.
        let mut old: serde_json::Value = serde_json::from_str(&enc).unwrap();
        old.as_object_mut().unwrap().remove("language");
        let loaded: Report = serde_json::from_value(old).unwrap();
        assert!(loaded.language.is_none());
    }
}
