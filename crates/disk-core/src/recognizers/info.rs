//! Models, app data and system space: mostly explained, rarely deleted by us.

use std::collections::HashSet;
use std::os::unix::fs::MetadataExt;

use crate::fmt::{self, l};
use crate::guards;
use crate::model::{ReclaimAction, ReclaimItem, RecognizeContext, Thing, ThingKind, Tier};
use crate::recognizers::dev_cache::{command, run, thing};
use crate::shell;
use crate::volume::VolumeInfo;

pub struct ModelRecognizer;

impl ModelRecognizer {
    pub fn recognize(ctx: &RecognizeContext) -> Vec<Thing> {
        let mut things: Vec<Thing> = Vec::new();
        let h = &ctx.home;
        let tree = ctx.tree;

        // Ollama: manifests list layers by digest; shared blobs are counted once.
        let ollama = format!("{h}/.ollama/models");
        if crate::paths::exists(&format!("{ollama}/manifests")) && shell::which("ollama").is_some()
        {
            let mut items: Vec<ReclaimItem> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            for rel in files_under(&format!("{ollama}/manifests")) {
                let p = format!("{ollama}/manifests/{rel}");
                if crate::paths::is_directory(&p) {
                    continue;
                }
                let Ok(data) = std::fs::read(&p) else {
                    continue;
                };
                let Ok(j) = serde_json::from_slice::<serde_json::Value>(&data) else {
                    continue;
                };
                let Some(layers) = j
                    .get("layers")
                    .and_then(|v| v.as_array())
                    .filter(|a| a.iter().all(|x| x.is_object()))
                else {
                    continue;
                };
                let mut size: u64 = 0;
                for layer in layers {
                    let (Some(dg), Some(s)) = (
                        layer.get("digest").and_then(|v| v.as_str()),
                        layer.get("size").and_then(|v| v.as_u64()),
                    ) else {
                        continue;
                    };
                    if seen.insert(dg.to_string()) {
                        size += s;
                    }
                }
                let parts: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
                if parts.len() < 2 {
                    continue;
                }
                let n = parts.len();
                let name = if n >= 3 && parts[n - 3] != "library" {
                    format!("{}/{}:{}", parts[n - 3], parts[n - 2], parts[n - 1])
                } else {
                    format!("{}:{}", parts[n - 2], parts[n - 1])
                };
                let pulled = std::fs::symlink_metadata(&p)
                    .ok()
                    .map(|m| m.mtime() as f64 + m.mtime_nsec() as f64 / 1e9);
                items.push(ReclaimItem::new(
                    format!("ollama:{name}"),
                    name.clone(),
                    None,
                    size,
                    None,
                    Tier::Regenerable,
                    command(&["ollama", "rm", &name]),
                    Some(format!("ollama pull {name}")),
                    l(
                        &format!("下载于 {}，可以重新 pull", fmt::ago(pulled, ctx.now)),
                        &format!("pulled {}, can be pulled again", fmt::ago(pulled, ctx.now)),
                    ),
                    false,
                ));
            }
            if !items.is_empty() {
                items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
                things.push(thing(
                    "model:ollama",
                    ThingKind::Model,
                    "Ollama",
                    Some(ollama.clone()),
                    ctx.size(&ollama),
                    items,
                ));
            }
        }

        // Hugging Face hub: one folder per repo (models--org--name).
        for (id, title, base) in [
            ("hf", "Hugging Face", format!("{h}/.cache/huggingface/hub")),
            (
                "modelscope",
                "ModelScope",
                format!("{h}/.cache/modelscope/hub"),
            ),
        ] {
            let Some(node) = tree.find(&base) else {
                continue;
            };
            let has_hf = id == "hf" && shell::which("hf").is_some();
            let mut items: Vec<ReclaimItem> = Vec::new();
            tree.walk(node, |j| {
                let name = tree.name(j);
                if j != node
                    && tree.size(j) >= 100_000_000
                    && (name.starts_with("models--")
                        || name.starts_with("datasets--")
                        || (id == "modelscope" && tree.parent(j) != Some(node)))
                {
                    let label = name
                        .replace("models--", "")
                        .replace("datasets--", "")
                        .replace("--", "/");
                    let path = tree.path(j);
                    let action = if has_hf {
                        command(&["hf", "cache", "rm", &label, "-y"])
                    } else {
                        ReclaimAction::Delete { path: path.clone() }
                    };
                    items.push(ReclaimItem::new(
                        format!("{id}:{label}"),
                        label,
                        Some(path),
                        tree.size(j),
                        None,
                        Tier::Regenerable,
                        action,
                        Some(l("用到时会重新下载", "re-downloaded when used")),
                        l(
                            &format!("最后改动 {}", fmt::ago(tree.newest(j), ctx.now)),
                            &format!("last changed {}", fmt::ago(tree.newest(j), ctx.now)),
                        ),
                        false,
                    ));
                    return false;
                }
                j == node || id == "modelscope"
            });
            if !items.is_empty() {
                items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
                things.push(thing(
                    format!("model:{id}"),
                    ThingKind::Model,
                    title,
                    Some(base),
                    tree.size(node),
                    items,
                ));
            }
        }

        // LM Studio and any other big weight files elsewhere.
        let lms = format!("{h}/.lmstudio/models");
        if let Some(node) = tree.find(&lms).filter(|&n| tree.size(n) >= 100_000_000) {
            let mut items: Vec<ReclaimItem> = Vec::new();
            for publisher in tree.children(node) {
                for repo in tree.children(publisher) {
                    if tree.size(repo) < 100_000_000 {
                        continue;
                    }
                    let path = tree.path(repo);
                    let mut item = ReclaimItem::new(
                        format!("lms:{path}"),
                        format!("{}/{}", tree.name(publisher), tree.name(repo)),
                        Some(path.clone()),
                        tree.size(repo),
                        None,
                        Tier::Yours,
                        ReclaimAction::Trash { path: path.clone() },
                        None,
                        l("LM Studio 模型", "LM Studio model"),
                        false,
                    );
                    if let Some(d) = guards::recent_change(&path, ctx.now) {
                        item.warnings.push(guards::recent_note(d, ctx.now));
                    }
                    items.push(item);
                }
            }
            if !items.is_empty() {
                items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
                things.push(thing(
                    "model:lmstudio",
                    ThingKind::Model,
                    "LM Studio",
                    Some(lms),
                    tree.size(node),
                    items,
                ));
            }
        }
        things
    }
}

pub struct AppDataRecognizer;

/// An app's data we only explain: where it is and how the app itself cleans it.
struct Known<'a> {
    path: String,
    title: String,
    advice: (&'a str, &'a str),
}

impl AppDataRecognizer {
    pub fn recognize(ctx: &RecognizeContext) -> Vec<Thing> {
        let h = &ctx.home;
        let known = [
            Known {
                path: format!("{h}/Library/Containers/com.tencent.xinWeChat"),
                title: l("微信", "WeChat"),
                advice: (
                    "在微信里打开 设置 → 通用 → 存储空间 清理聊天文件",
                    "In WeChat: Settings → General → Storage",
                ),
            },
            Known {
                path: format!("{h}/Library/Application Support/Google/Chrome"),
                title: "Chrome".to_string(),
                advice: (
                    "浏览记录、Cookie 和缓存可以在「浏览器」里清（Chrome 要先退出），或者用 Chrome 的「清除浏览数据」；不要直接删这个文件夹",
                    "Clear history, cookies and cache under Browsers (quit Chrome first) or with Chrome's Clear browsing data; don't delete the folder",
                ),
            },
            Known {
                path: format!("{h}/Library/Application Support/Claude/vm_bundles"),
                title: l("Claude 虚拟机镜像", "Claude VM bundles"),
                advice: (
                    "Claude 桌面版运行代码用的虚拟机，删了会重新下载",
                    "VM images used by the Claude app; re-downloaded if removed",
                ),
            },
            Known {
                path: format!("{h}/Library/Group Containers/HUAQ24HBR6.dev.orbstack"),
                title: l("OrbStack 虚拟机", "OrbStack VM"),
                advice: (
                    "在“缓存”里清 Docker 构建缓存和悬空镜像；~/OrbStack 是它的挂载点，不另占空间",
                    "Prune Docker build cache under Caches; ~/OrbStack is a mount, not extra space",
                ),
            },
            Known {
                path: format!("{h}/Library/Application Support/LarkShell"),
                title: l("飞书", "Lark"),
                advice: (
                    "在飞书 设置 → 通用 → 清理缓存",
                    "In Lark: Settings → General → Clear cache",
                ),
            },
            Known {
                path: format!("{h}/Library/Application Support/Notion"),
                title: "Notion".to_string(),
                advice: (
                    "在 Notion 设置里清缓存，或退出后删 Partitions 下的 Cache",
                    "Clear cache in Notion settings",
                ),
            },
            Known {
                path: format!("{h}/Library/Application Support/MobileSync/Backup"),
                title: l("iPhone 备份", "iPhone backups"),
                advice: (
                    "在 访达 → 你的 iPhone → 管理备份 里删除旧备份",
                    "Finder → your iPhone → Manage Backups",
                ),
            },
        ];
        let mut things: Vec<Thing> = Vec::new();
        for k in &known {
            let bytes = ctx.size(&k.path);
            if bytes < 1_000_000_000 {
                continue;
            }
            let advice = l(k.advice.0, k.advice.1);
            let mut t = thing(
                format!("app:{}", k.path),
                ThingKind::AppData,
                &k.title,
                Some(k.path.clone()),
                bytes,
                vec![ReclaimItem::new(
                    format!("app:{}", k.path),
                    k.title.clone(),
                    Some(k.path.clone()),
                    bytes,
                    None,
                    Tier::Guide,
                    ReclaimAction::None,
                    None,
                    advice.clone(),
                    false,
                )],
            );
            t.detail = Some(advice);
            things.push(t);
        }
        things.sort_by_key(|t| std::cmp::Reverse(t.bytes));
        things
    }
}

pub struct SystemRecognizer;

impl SystemRecognizer {
    pub fn recognize(ctx: &RecognizeContext, volume: &VolumeInfo) -> Vec<Thing> {
        let mut things: Vec<Thing> = Vec::new();
        let trash = format!("{}/.Trash", ctx.home);
        let tb = ctx.size(&trash);
        if tb >= 100_000_000 {
            let mut t = thing(
                "system:trash",
                ThingKind::System,
                l("废纸篓", "Trash"),
                Some(trash.clone()),
                tb,
                vec![ReclaimItem::new(
                    "system:trash",
                    l("清空废纸篓", "Empty Trash"),
                    Some(trash),
                    tb,
                    None,
                    Tier::Yours,
                    command(&[
                        "osascript",
                        "-e",
                        "tell application \"Finder\" to empty trash",
                    ]),
                    None,
                    l("这些是你之前删掉的文件", "files you deleted earlier"),
                    false,
                )],
            );
            t.detail = Some(l(
                "放进废纸篓的东西还占着空间，清空后才会腾出",
                "items in the Trash still use space until it is emptied",
            ));
            things.push(t);
        }
        let listed = run(&["tmutil", "listlocalsnapshots", "/"], 10.0);
        let snaps: Vec<&str> = listed
            .stdout
            .split('\n')
            .filter(|s| s.starts_with("com.apple"))
            .collect();
        if !snaps.is_empty() {
            let n = snaps.len();
            let mut t = thing(
                "system:snapshots",
                ThingKind::System,
                l("本地快照", "Local snapshots"),
                None,
                0,
                Vec::new(),
            );
            t.detail = Some(l(
                &format!(
                    "{n} 个系统快照（更新或时间机器创建）。快照占用的空间扫描不到；有快照时，删掉文件也不会立刻腾出空间。"
                ),
                &format!(
                    "{n} system snapshots. Their space can't be measured by scanning, and deleted files stay allocated while a snapshot holds them."
                ),
            ));
            things.push(t);
        }
        let scanned = ctx.tree.unique_total();
        let hidden = volume.data_used.saturating_sub(scanned);
        let denied = ctx.tree.stats().denied_dirs;
        let mut t = thing(
            "system:hidden",
            ThingKind::System,
            l("数据卷里扫描不到的部分", "Not visible to the scan"),
            None,
            hidden,
            Vec::new(),
        );
        t.detail = Some(l(
            &format!(
                "数据卷已用 {} − 扫描到 {}：快照占用、没有权限读的目录（{denied} 个）等。可清除空间约 {}，macOS 需要时会自动释放。",
                fmt::bytes(volume.data_used),
                fmt::bytes(scanned),
                fmt::bytes(volume.purgeable())
            ),
            &format!(
                "data volume used {} − scanned {}: snapshot space, unreadable folders ({denied}), etc. About {} is purgeable; macOS frees it when needed.",
                fmt::bytes(volume.data_used),
                fmt::bytes(scanned),
                fmt::bytes(volume.purgeable())
            ),
        ));
        things.push(t);
        if volume.other_volumes() > 0 {
            let mut t = thing(
                "system:volumes",
                ThingKind::System,
                l("系统卷和虚拟内存", "System, VM and other volumes"),
                None,
                volume.other_volumes(),
                Vec::new(),
            );
            t.detail = Some(l(
                "同一块盘上的 macOS 系统卷、交换文件、Preboot、Recovery 等，由系统管理",
                "the sealed macOS volume, swap, Preboot, Recovery…, managed by macOS",
            ));
            things.push(t);
        }
        things
    }
}

/// Every file below `root` (not following folder links), by relative path, as
/// `FileManager.enumerator(atPath:)` lists them.
fn files_under(root: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_string(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let child = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            match e.file_type() {
                Ok(t) if t.is_dir() => stack.push((format!("{dir}/{name}"), child)),
                _ => out.push(child),
            }
        }
    }
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::insights::ActivityIndex;
    use crate::model::{Planner, Report};
    use crate::recognizers::dev_cache::fx::Fixture;
    use crate::recognizers::large_file::LargeFileRecognizer;
    use crate::recognizers::project::ProjectRecognizer;

    /// The map offers Clean Up only for a block that is itself a listed item, or that an item's
    /// action removes; never for what is inside one, a thing's own folder, or a guide.
    #[test]
    fn map_adds_only_listed_items() {
        let f = Fixture::new("map");
        f.file("proj/.git/HEAD", 0, Some("ref")).unwrap();
        f.file("proj/package.json", 0, Some("{}")).unwrap();
        f.file("proj/pnpm-lock.yaml", 0, Some("lock")).unwrap();
        f.file("proj/node_modules/x/big.bin", 30, None).unwrap();
        f.file("Movies/clip.mov", 3, None).unwrap();
        f.age(120);
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let mut ctx =
            RecognizeContext::new(&tree, &activity, fmt::now(), 30, crate::paths::home_dir());
        ctx.allow_any_path = true;
        let (projects, _) = ProjectRecognizer::recognize(&ctx);
        let covered: Vec<String> = projects
            .iter()
            .flat_map(|t| t.items.iter().filter_map(|i| i.path.clone()))
            .collect();
        let large =
            LargeFileRecognizer::recognize_from(&ctx, &covered, None, 2_000_000, 20_000_000);
        let (app, data) = (f.path("Apps/Foo.app"), f.path("Library/Foo"));
        let uninstall = ReclaimItem::new(
            format!("apps:uninstall:{app}"),
            "Uninstall Foo",
            Some(app.clone()),
            2,
            None,
            Tier::Yours,
            ReclaimAction::Compound {
                actions: vec![
                    ReclaimAction::Trash { path: app.clone() },
                    ReclaimAction::Trash { path: data.clone() },
                ],
            },
            None,
            "",
            false,
        );
        let guide = ReclaimItem::new(
            "guide:foo",
            "Foo",
            Some(format!("{data}/Cache")),
            1,
            None,
            Tier::Guide,
            ReclaimAction::None,
            None,
            "",
            false,
        );
        let mut foo = Thing::new(format!("app:{app}"), ThingKind::App, "Foo", Some(app), 2);
        foo.items = vec![uninstall.clone(), guide];
        let mut things = projects;
        things.extend(large);
        things.push(foo);
        // Blocks as the map names them: paths from the tree.
        let ids = |rel: &str| -> Vec<String> {
            let p = tree
                .find(&f.path(rel))
                .map(|n| tree.path(n))
                .unwrap_or_else(|| f.path(rel));
            Report::items_at(&p, &things)
                .into_iter()
                .map(|(_, item)| item.id)
                .collect()
        };

        assert_eq!(
            ids("Movies/clip.mov"),
            vec![format!("large:{}", f.path("Movies/clip.mov"))]
        );
        assert_eq!(
            Report::items_at(&f.path("Movies/clip.mov"), &things)
                .first()
                .map(|(t, _)| t.kind),
            Some(ThingKind::LargeFile)
        );
        assert_eq!(
            ids("proj/node_modules"),
            vec![format!("art:{}", f.path("proj/node_modules"))]
        );
        assert!(ids("proj/node_modules/x/big.bin").is_empty()); // inside an item
        assert!(ids("proj").is_empty()); // a project, not an item
        assert!(ids("Movies").is_empty());
        assert_eq!(ids("Apps/Foo.app"), vec![uninstall.id.clone()]);
        assert_eq!(ids("Library/Foo"), vec![uninstall.id.clone()]); // removed with the app
        assert!(ids("Library/Foo/Cache").is_empty()); // a guide can't be selected
    }

    #[test]
    fn covered_items_are_not_counted_twice() {
        let mut a = ReclaimItem::new(
            "a",
            "a",
            None,
            10,
            None,
            Tier::Regenerable,
            ReclaimAction::None,
            None,
            "",
            true,
        );
        let b = ReclaimItem::new(
            "b",
            "b",
            None,
            5,
            None,
            Tier::Regenerable,
            ReclaimAction::None,
            None,
            "",
            true,
        );
        a.covers = vec!["b".into()];
        let t = thing("t", ThingKind::DevCache, "t", None, 10, vec![a, b]);
        assert_eq!(t.reclaimable(), 10);
        assert_eq!(Planner::plan(&[t], None).freed, 10);
    }
}
