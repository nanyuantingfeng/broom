//! Big files nothing else explains: installers left in Downloads, videos, disk images and
//! virtual machines, archives, model weights outside the model stores, apps outside
//! Applications. Only what the other recognizers didn't already list, only in the home folder
//! (not its Library or dot folders, which belong to apps and tools) and `/Users/Shared`.
//!
//! They are your files: listed largest first per kind, never preselected, moved to the Trash.
//! Files git tracks are left out, since the executor would refuse them anyway.

use std::collections::{HashMap, HashSet};

use objc2_core_foundation::{CFArray, CFRetained, CFString, CFURL};
use objc2_core_services::{MDItem, kMDItemWhereFroms};

use crate::fastscan::{
    F_COLLAPSED, F_DATALESS, F_DENIED, F_DETACHED, F_FILE, F_MOUNTPOINT, F_PACKAGE, M_GIT,
};
use crate::fmt::{self, l};
use crate::guards::{is_denied, recent_change, recent_note};
use crate::insights::spotlight_last_used;
use crate::model::{ReclaimAction, ReclaimItem, RecognizeContext, Thing, ThingKind, Tier};

use crate::shell;
use crate::tree::{NodeID, ScanTree};

use super::app::{App, AppRecognizer};
use super::project::ProjectRecognizer;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    Installer,
    Vm,
    Video,
    Audio,
    Archive,
    Model,
    App,
    Other,
}

impl Group {
    pub const ALL: [Group; 8] = [
        Group::Installer,
        Group::Vm,
        Group::Video,
        Group::Audio,
        Group::Archive,
        Group::Model,
        Group::App,
        Group::Other,
    ];

    pub fn as_str(&self) -> &'static str {
        match self {
            Group::Installer => "installer",
            Group::Vm => "vm",
            Group::Video => "video",
            Group::Audio => "audio",
            Group::Archive => "archive",
            Group::Model => "model",
            Group::App => "app",
            Group::Other => "other",
        }
    }

    pub fn title(&self) -> String {
        match self {
            Group::Installer => l("安装包和磁盘映像", "Installers and disk images"),
            Group::Vm => l("虚拟机", "Virtual machines"),
            Group::Video => l("视频", "Videos"),
            Group::Audio => l("音频", "Audio"),
            Group::Archive => l("压缩包", "Archives"),
            Group::Model => l("模型权重", "Model weights"),
            Group::App => l("「应用程序」以外的应用", "Apps outside Applications"),
            Group::Other => l("其他大文件", "Other large files"),
        }
    }
}

fn file_group(ext: &str) -> Option<Group> {
    Some(match ext {
        "dmg" | "iso" | "img" | "pkg" | "mpkg" | "xip" | "ipsw" | "sparseimage" | "cdr"
        | "toast" => Group::Installer,
        "vmdk" | "vdi" | "qcow2" | "vhd" | "vhdx" | "ova" | "hdd" => Group::Vm,
        "mp4" | "mov" | "m4v" | "mkv" | "avi" | "webm" | "flv" | "wmv" | "mts" | "m2ts" | "mpg"
        | "mpeg" | "3gp" | "mxf" => Group::Video,
        "wav" | "aif" | "aiff" | "flac" | "mp3" | "m4a" | "aac" | "ogg" | "caf" | "ape" => {
            Group::Audio
        }
        "zip" | "tar" | "gz" | "tgz" | "bz2" | "tbz" | "tbz2" | "xz" | "txz" | "zst" | "7z"
        | "rar" | "lz4" | "lzma" => Group::Archive,
        "gguf" | "safetensors" | "ckpt" | "pt" | "pth" | "onnx" | "mlmodel" | "npz" | "h5" => {
            Group::Model
        }
        _ => return None,
    })
}

/// Bundles worth listing as one file. Libraries (Photos, Final Cut…) are never touched.
fn package_group(ext: &str) -> Option<Group> {
    Some(match ext {
        "app" => Group::App,
        "sparsebundle" => Group::Installer,
        "pvm" | "vmwarevm" | "utm" => Group::Vm,
        _ => return None,
    })
}

/// Pieces of something bigger that are useless, or harmful, to remove one by one: an encrypted
/// Cryptomator vault's chunks.
const PIECES: [&str; 2] = ["c9r", "c9s"];

/// The group a file or bundle belongs to; None for what isn't listed.
pub fn group(name: &str, package: bool) -> Option<Group> {
    let ext = crate::fastscan::ext_of(name)
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if package {
        return package_group(&ext);
    }
    if PIECES.contains(&ext.as_str()) {
        return None;
    }
    Some(file_group(&ext).unwrap_or(Group::Other))
}

/// Kept per group, largest first, so an expanded group stays a reasonable length.
const PER_GROUP: usize = 50;

pub struct LargeFileRecognizer;

impl LargeFileRecognizer {
    /// `covered`: paths other recognizers already offer; nothing inside them is listed.
    /// `apps`: installed apps, to tell which installers were already used.
    pub fn recognize(
        ctx: &RecognizeContext,
        covered: &[String],
        apps: Option<&[App]>,
    ) -> Vec<Thing> {
        Self::recognize_from(ctx, covered, apps, 100_000_000, 20_000_000)
    }

    /// The same, naming the smallest file listed and the smallest installer listed.
    pub fn recognize_from(
        ctx: &RecognizeContext,
        covered: &[String],
        apps: Option<&[App]>,
        min_bytes: u64,
        min_installer_bytes: u64,
    ) -> Vec<Thing> {
        let tree = ctx.tree;
        let roots: Vec<NodeID> = if ctx.allow_any_path {
            tree.children(ScanTree::ROOT)
        } else {
            [ctx.home.clone(), "/Users/Shared".to_string()]
                .iter()
                .filter_map(|p| tree.find(p))
                .collect()
        };
        let mut skip: HashSet<NodeID> = covered.iter().filter_map(|p| tree.find(p)).collect();
        skip.extend(tree.find(&format!("{}/Library", ctx.home)));
        let floor = min_bytes.min(min_installer_bytes);

        let mut hits: Vec<(NodeID, Group)> = Vec::new();
        for r in &roots {
            tree.walk(*r, |j| {
                if j == *r {
                    return true;
                }
                let n = tree.node(j);
                // Nothing big enough below: the cheap test first.
                if n.t_alloc() + n.t_shared() < floor {
                    return false;
                }
                if n.flags() & (F_DETACHED | F_MOUNTPOINT | F_DENIED | F_DATALESS) != 0
                    || skip.contains(&j)
                {
                    return false;
                }
                let name = tree.name(j).to_string();
                if name.starts_with('.') {
                    return false; // dot folders belong to tools
                }
                let size = n.t_alloc() + n.t_shared();
                if n.flags() & F_FILE != 0 {
                    if let Some(g) = group(&name, false) {
                        let least = if g == Group::Installer {
                            min_installer_bytes
                        } else {
                            min_bytes
                        };
                        if size >= least {
                            hits.push((j, g));
                        }
                    }
                    return false;
                }
                if n.flags() & F_PACKAGE != 0 {
                    if let Some(g) = group(&name, true) {
                        if size >= min_bytes {
                            hits.push((j, g));
                        }
                    }
                    return false;
                }
                n.flags() & F_COLLAPSED == 0
            });
        }
        // A model split into shards goes as one folder: trashing a single shard breaks it.
        let mut models: HashSet<NodeID> = HashSet::new();
        let stops: HashSet<NodeID> = roots.iter().copied().chain(skip.iter().copied()).collect();
        for h in hits.iter().filter(|h| h.1 == Group::Model) {
            if let Some(m) = model_folder(tree, h.0, &stops, &hits) {
                models.insert(m);
            }
        }
        if !models.is_empty() {
            hits.retain(|h| {
                let mut cur = Some(h.0);
                while let Some(c) = cur {
                    if c == ScanTree::ROOT {
                        break;
                    }
                    if models.contains(&c) {
                        return false;
                    }
                    cur = tree.parent(c);
                }
                true
            });
            hits.extend(models.iter().map(|&m| (m, Group::Model)));
        }
        // Leave out what can't be moved anyway: protected places, privacy-guarded folders, git-tracked files.
        hits.retain(|h| {
            let p = tree.path(h.0);
            !is_denied(&p) && !ctx.is_off_limits(&p)
        });
        let tracked = tracked_by_git(tree, hits.iter().map(|h| h.0).collect());
        hits.retain(|h| !tracked.contains(&h.0));

        let own = AppRecognizer::installed(&[
            "/Applications".to_string(),
            format!("{}/Applications", ctx.home),
        ]);
        let installed = installed_names(apps.unwrap_or(&own));
        let mut things: Vec<Thing> = Vec::new();
        for g in Group::ALL {
            let mut all: Vec<NodeID> = hits.iter().filter(|h| h.1 == g).map(|h| h.0).collect();
            all.sort_by_key(|&n| std::cmp::Reverse(tree.size(n)));
            if all.is_empty() {
                continue;
            }
            let shown: Vec<NodeID> = all.iter().take(PER_GROUP).copied().collect();
            let items: Vec<ReclaimItem> = shown
                .iter()
                .map(|&n| Self::item(ctx, n, g, &installed))
                .collect();
            let rest = &all[shown.len()..];
            let mut detail = if all.len() == 1 {
                "1 item".to_string()
            } else {
                l(
                    &format!("{} 个", all.len()),
                    &format!("{} items", all.len()),
                )
            };
            if g == Group::Other {
                detail += &l(
                    "，类型认不出来，可能是别的程序在用的数据",
                    "; types not recognized, so they may be another program's data",
                );
            }
            if !rest.is_empty() {
                let b: u64 = rest.iter().map(|&n| tree.size(n)).sum();
                detail += &l(
                    &format!(
                        "，列出最大的 {} 个，其余 {} 个共 {}",
                        shown.len(),
                        rest.len(),
                        fmt::bytes(b)
                    ),
                    &format!(
                        "; the largest {} listed, the other {} add up to {}",
                        shown.len(),
                        rest.len(),
                        fmt::bytes(b)
                    ),
                );
            }
            let bytes: u64 = items.iter().map(|i| i.bytes).sum();
            let mut t = Thing::new(
                format!("large:{}", g.as_str()),
                ThingKind::LargeFile,
                g.title(),
                None,
                bytes,
            );
            t.detail = Some(detail);
            t.items = items;
            things.push(t);
        }
        things.sort_by_key(|t| std::cmp::Reverse(t.bytes));
        things
    }

    fn item(
        ctx: &RecognizeContext,
        j: NodeID,
        g: Group,
        installed: &HashMap<String, String>,
    ) -> ReclaimItem {
        let tree = ctx.tree;
        let n = tree.node(j);
        let path = tree.path(j);
        let name = tree.name(j).to_string();
        let mut parts: Vec<String> = Vec::new();
        if g == Group::Installer {
            if let Some(app) = installed_app(&name, installed) {
                parts.push(l(
                    &format!("已经装了 {app}"),
                    &format!("{app} is already installed"),
                ));
            }
        }
        if g == Group::App {
            parts.push(l(
                "不在「应用程序」文件夹里",
                "not in the Applications folder",
            ));
        }
        if let Some(used) = spotlight_last_used(&path) {
            parts.push(l(
                &format!("上次打开 {}", fmt::ago(Some(used), ctx.now)),
                &format!("last opened {}", fmt::ago(Some(used), ctx.now)),
            ));
        }
        if let Some(from) = spotlight_where_froms(&path)
            .iter()
            .filter_map(|u| host(u))
            .next()
        {
            parts.push(l(
                &format!("下载自 {from}"),
                &format!("downloaded from {from}"),
            ));
        }
        parts.push(l(
            &format!("修改于 {}", fmt::ago(tree.newest(j), ctx.now)),
            &format!("modified {}", fmt::ago(tree.newest(j), ctx.now)),
        ));

        let mut warnings: Vec<String> = Vec::new();
        if is_ubiquitous(&path) {
            warnings.push(l(
                "在 iCloud 云盘里：移到废纸篓会从你所有的设备上删掉",
                "In iCloud Drive: moving it to the Trash removes it from all your devices",
            ));
        }
        if [
            "/Music/Music/Media",
            "/Music/iTunes/iTunes Media",
            "/Movies/TV/Media",
        ]
        .iter()
        .any(|s| path.contains(s))
        {
            warnings.push(l(
                "「音乐」或「视频」App 资料库里的文件：在 App 里删，资料库才不会留下找不到的条目",
                "Part of the Music or TV library: delete it in the app so the library doesn't keep a broken entry",
            ));
        }
        if g == Group::Vm {
            warnings.push(l(
                "虚拟机的整块磁盘：确认里面没有要留的东西",
                "A whole virtual machine disk: make sure nothing in it is still needed",
            ));
        }
        // Still being worked on, perhaps: said on the item, and it goes if ticked all the same.
        if let Some(d) = recent_change(&path, ctx.now) {
            warnings.push(recent_note(d, ctx.now));
        }

        let mut item = ReclaimItem::new(
            format!("large:{path}"),
            name,
            Some(path.clone()),
            tree.size(j),
            Some(n.t_alloc()),
            Tier::Yours,
            ReclaimAction::Trash { path },
            Some(l("从废纸篓放回", "put back from the Trash")),
            parts.join(" · "),
            false,
        );
        item.warnings = warnings;
        item.estimate_is_lower_bound = n.t_shared() > 0;
        item
    }
}

fn host(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let h = rest.split(['/', '?', '#']).next()?;
    if h.is_empty() {
        return None;
    }
    Some(h.strip_prefix("www.").unwrap_or(h).to_string())
}

/// Where the file was downloaded from, as Spotlight recorded it.
fn spotlight_where_froms(path: &str) -> Vec<String> {
    objc2::rc::autoreleasepool(|_| {
        let name = CFString::from_str(path);
        // SAFETY: plain CoreServices calls with owned objects; kMDItemWhereFroms is an array of URLs.
        // Spotlight throws an Objective-C exception for some paths: one is "not recorded", not a crash.
        let found = || -> Option<Vec<String>> {
            // SAFETY: plain CoreServices calls with owned objects; kMDItemWhereFroms is an array of URLs.
            unsafe {
                let item = MDItem::new(None, Some(&name))?;
                let value = item.attribute(kMDItemWhereFroms)?;
                let arr: CFRetained<CFArray<CFURL>> = CFRetained::cast_unchecked(value);
                Some(arr.iter().map(|u| u.string().to_string()).collect())
            }
        };
        objc2::exception::catch(std::panic::AssertUnwindSafe(found))
            .ok()
            .flatten()
            .unwrap_or_default()
    })
}

/// Whether the file lives in iCloud Drive (an `com.apple.ubd` user on it, or the ubiquity xattr).
fn is_ubiquitous(path: &str) -> bool {
    let key = c"com.apple.ubiquity";
    let p = match std::ffi::CString::new(path) {
        Ok(p) => p,
        Err(_) => return false,
    };
    // SAFETY: plain xattr call on a valid path.
    let n = unsafe { libc::getxattr(p.as_ptr(), key.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
    n > 0
}

/// The folder a model's weights belong to: a diffusers pipeline (`model_index.json`), or a
/// Hugging Face style folder with `config.json` next to its shards. None when the file stands
/// alone, when the folder is a project, or when weights are less than half of it.
fn model_folder(
    tree: &ScanTree,
    file: NodeID,
    stops: &HashSet<NodeID>,
    hits: &[(NodeID, Group)],
) -> Option<NodeID> {
    let mut found: Option<NodeID> = None;
    let mut cur = tree.parent(file);
    for depth in 0..4 {
        let c = cur?;
        if c == ScanTree::ROOT || stops.contains(&c) {
            break;
        }
        if tree.node(c).markers() & ProjectRecognizer::MANIFEST_MASK != 0 {
            break;
        }
        let p = tree.path(c);
        if crate::paths::exists(&format!("{p}/model_index.json")) {
            found = Some(c);
            break;
        }
        if depth == 0 && crate::paths::exists(&format!("{p}/config.json")) {
            found = Some(c);
        }
        cur = tree.parent(c);
    }
    let f = found?;
    let prefix = format!("{}/", tree.path(f));
    let weights: u64 = hits
        .iter()
        .filter(|h| h.1 == Group::Model && tree.path(h.0).starts_with(&prefix))
        .map(|h| tree.size(h.0))
        .sum();
    (weights * 2 >= tree.size(f)).then_some(f)
}

/// "googlechrome" → "Google Chrome": installed apps by their names with only letters and digits.
fn installed_names(apps: &[App]) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = HashMap::new();
    for a in apps {
        for n in std::iter::once(&a.name).chain(a.folder_names.iter()) {
            let k = squash(n);
            if k.chars().count() >= 3 {
                out.entry(k).or_insert_with(|| a.name.clone());
            }
        }
    }
    out
}

fn squash(s: &str) -> String {
    s.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

/// The installed app an installer is for, by its file name: "Cursor-darwin-arm64.dmg",
/// "OrbStack_v1.9.2_arm64.dmg" and "googlechrome.dmg" all name their app in the first words.
fn installed_app(file: &str, installed: &HashMap<String, String>) -> Option<String> {
    let mut base = file.to_string();
    loop {
        // "x.tar.gz" → "x"
        let ext = crate::fastscan::ext_of(&base).unwrap_or("");
        if ext.is_empty() || ext.len() > 4 || !ext.chars().all(char::is_alphabetic) {
            break;
        }
        base = base[..base.len() - ext.len() - 1].to_string();
    }
    let lowered = base.to_lowercase();
    let words: Vec<&str> = lowered.split(|c: char| " -_.()[]+".contains(c)).collect();
    let mut key = String::new();
    for w in words {
        // Version numbers and platform tags end the name.
        let first = w.chars().next().unwrap_or(' ');
        if first.is_ascii_digit()
            || (first == 'v' && w.chars().nth(1).is_some_and(|c| c.is_ascii_digit()))
        {
            break;
        }
        key += &squash(w);
        if key.chars().count() >= 3 {
            if let Some(app) = installed.get(&key) {
                return Some(app.clone());
            }
        }
    }
    None
}

/// The hits git tracks: one `git ls-files` per repository, in parallel.
fn tracked_by_git(tree: &ScanTree, nodes: Vec<NodeID>) -> HashSet<NodeID> {
    let mut by_repo: Vec<(NodeID, Vec<(NodeID, String)>)> = Vec::new();
    for j in nodes {
        let mut cur = tree.parent(j);
        while let Some(c) = cur {
            if c == ScanTree::ROOT {
                break;
            }
            if tree.has_marker(c, M_GIT) {
                // Paths relative to the repository: git compares absolute ones with its resolved
                // root (/private/var for /var), and would call them outside the repository.
                let root = tree.path(c);
                let rel = tree.path(j)[root.len() + 1..].to_string();
                match by_repo.iter_mut().find(|(r, _)| *r == c) {
                    Some((_, files)) => files.push((j, rel)),
                    None => by_repo.push((c, vec![(j, rel)])),
                }
                break;
            }
            cur = tree.parent(c);
        }
    }
    let slots: Vec<std::sync::Mutex<HashSet<NodeID>>> = by_repo
        .iter()
        .map(|_| std::sync::Mutex::new(HashSet::new()))
        .collect();
    std::thread::scope(|scope| {
        for ((r, files), slot) in by_repo.iter().zip(&slots) {
            scope.spawn(move || {
                let mut argv: Vec<String> = vec![
                    "git".into(),
                    "-C".into(),
                    tree.path(*r),
                    "ls-files".into(),
                    "-z".into(),
                    "--".into(),
                ];
                argv.extend(files.iter().map(|(_, rel)| format!(":(literal){rel}")));
                let res = shell::run_full(&argv, None, 30.0, &[], &|| false);
                let mut out = slot.lock().expect("slot lock");
                // Fails closed: if git can't answer, treat them all as tracked.
                if !res.ok() {
                    out.extend(files.iter().map(|(n, _)| *n));
                    return;
                }
                let listed: Vec<&str> = res.stdout.split('\0').collect();
                for (node, rel) in files {
                    if listed
                        .iter()
                        .any(|l| *l == rel || l.starts_with(&format!("{rel}/")))
                    {
                        out.insert(*node);
                    }
                }
            });
        }
    });
    let mut out = HashSet::new();
    for s in &slots {
        out.extend(s.lock().expect("slot lock").iter().copied());
    }
    out
}
