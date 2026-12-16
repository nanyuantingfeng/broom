//! Global developer caches. Wherever a tool has its own cleanup command we use it, because the
//! tool knows its internal references.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;

use crate::fastscan::F_DIR;
use crate::fmt::{self, l};
use crate::guards::{self, Program, QUIET_PERIOD};
use crate::model::{
    CommandTarget, FolderID, ReclaimAction, ReclaimItem, RecognizeContext, Thing, ThingKind, Tier,
};
use crate::recognizers::project::VenvRef;
use crate::shared_accounting::SharedAccounting;
use crate::shell::{self, ShellResult};
use crate::store;
use crate::sys;
use crate::tree::{NodeID, ScanTree};

/// A project of ours for `bun pm cache rm` to run in: bun's `pm` commands look for a
/// package.json above the working directory, and an app opened from Finder works in "/", where
/// there is none. Its manifest must be readable before bun is asked anything.
pub fn bun_project() -> Option<String> {
    let dir = store::support_dir().join("bun");
    let manifest = dir.join("package.json");
    store::ensure().ok()?;
    std::fs::create_dir_all(&dir).ok()?;
    if !manifest.exists() {
        std::fs::write(&manifest, br#"{"private":true}"#).ok()?;
    }
    let text = std::fs::read_to_string(&manifest).ok()?;
    serde_json::from_str::<serde_json::Value>(&text).ok()?;
    Some(dir.to_string_lossy().into_owned())
}

/// Where bun says its cache is, asked from our project. `bun pm cache rm` clears this folder,
/// whatever `$BUN_INSTALL`, `$XDG_CACHE_HOME` or a bunfig.toml say, so it also answers whether
/// the command would clear the folder the item lists.
pub fn bun_cache_dir(project: &str, env: &[(&str, &str)]) -> Option<String> {
    let r: ShellResult = shell::run_full(
        &["bun".into(), "pm".into(), "cache".into()],
        Some(project),
        10.0,
        env,
        &|| false,
    );
    if !r.ok() {
        return None;
    }
    let p = r.stdout.trim();
    (!p.is_empty()).then(|| p.to_string())
}

pub fn same_path(a: &str, b: &str) -> bool {
    crate::paths::canonical(a) == crate::paths::canonical(b)
}

/// A stand-in for bun's answer to `bun pm cache`, as the tests give it.
type CacheAnswer<'a> = Option<&'a dyn Fn(&str) -> Option<String>>;

/// A stand-in for `ps`, as the tests give it.
type Programs<'a> = Option<&'a dyn Fn() -> Option<Vec<Program>>>;

pub struct DevCacheRecognizer;

impl DevCacheRecognizer {
    pub fn recognize(
        ctx: &RecognizeContext,
        venvs: &[VenvRef],
        preselected_venv_ids: &HashSet<String>,
        log: &dyn Fn(&str),
    ) -> Vec<Thing> {
        let h = &ctx.home;
        let running_snapshot = guards::running_programs();
        let simple = |id: &str,
                      title: &str,
                      path: String,
                      tool: Option<&str>,
                      argv: Option<&[&str]>,
                      reason: String,
                      preselect: bool|
         -> Option<Thing> {
            let bytes = ctx.size(&path);
            if bytes < 50_000_000 {
                return None;
            }
            let action = match (argv, tool) {
                (Some(argv), Some(tool)) if shell::which(tool).is_some() => command(argv),
                _ => ReclaimAction::Delete { path: path.clone() },
            };
            Some(thing(
                format!("cache:{id}"),
                ThingKind::DevCache,
                title,
                Some(path.clone()),
                bytes,
                vec![ReclaimItem::new(
                    format!("cache:{id}"),
                    title,
                    Some(path),
                    bytes,
                    None,
                    Tier::Regenerable,
                    action,
                    None,
                    reason,
                    preselect,
                )],
            ))
        };

        // Run slow external-tool probes concurrently while keeping deterministic output order.
        let running_ref = running_snapshot.as_deref();
        let (uv_res, bun_res, pnpm_res, npx_res, sim_res, dd_res, docker_res) =
            std::thread::scope(|s| {
                let h_bun = s.spawn(move || {
                    let running_fn = || running_ref.map(|p| p.to_vec());
                    Self::bun(ctx, None, None, None, Some(&running_fn))
                });
                let h_pnpm = s.spawn(|| {
                    let pnpm = shell::which("pnpm")?;
                    let r: ShellResult = shell::run_full(
                        &[pnpm, "store".into(), "path".into()],
                        None,
                        10.0,
                        &[],
                        &|| false,
                    );
                    let store = r.stdout.trim();
                    if store.is_empty() {
                        return None;
                    }
                    let bytes = ctx.size(store);
                    if bytes < 100_000_000 {
                        return None;
                    }
                    let mut it = ReclaimItem::new(
                        "cache:pnpm",
                        "pnpm store prune",
                        Some(store.to_string()),
                        bytes,
                        Some(0),
                        Tier::Regenerable,
                        command(&["pnpm", "store", "prune"]),
                        None,
                        l(
                            "只删除没有项目在用的包",
                            "removes only packages no project references",
                        ),
                        true,
                    );
                    it.estimate_is_lower_bound = true;
                    Some(thing(
                        "cache:pnpm",
                        ThingKind::DevCache,
                        "pnpm store",
                        Some(store.to_string()),
                        bytes,
                        vec![it],
                    ))
                });
                let h_npx = s.spawn(move || Self::npx_with_programs(ctx, None, running_ref));
                let h_sim = s.spawn(|| Self::simulators(ctx));
                let h_dd = s.spawn(|| Self::derived_data(ctx));
                let h_docker = s.spawn(|| Self::docker(ctx));

                // `uv` uses `log` (non-Sync), so run it on the calling thread in parallel with the rest.
                let uv_res = Self::uv(ctx, venvs, preselected_venv_ids, log);

                (
                    uv_res,
                    h_bun.join().ok().flatten(),
                    h_pnpm.join().ok().flatten(),
                    h_npx.join().ok().flatten(),
                    h_sim.join().ok().flatten(),
                    h_dd.join().ok().flatten(),
                    h_docker.join().ok().flatten(),
                )
            });

        let mut things: Vec<Thing> = Vec::new();
        if let Some(t) = uv_res {
            things.push(t);
        }
        things.extend(simple(
            "npm",
            "npm cache",
            format!("{h}/.npm/_cacache"),
            Some("npm"),
            Some(&["npm", "cache", "clean", "--force"]),
            l(
                "npm 下载缓存，需要时会重新下载",
                "npm download cache, re-downloaded on demand",
            ),
            true,
        ));
        if let Some(t) = bun_res {
            things.push(t);
        }
        things.extend(simple(
            "yarn",
            "Yarn cache",
            format!("{h}/Library/Caches/Yarn"),
            Some("yarn"),
            Some(&["yarn", "cache", "clean"]),
            l("Yarn 下载缓存", "Yarn download cache"),
            true,
        ));
        things.extend(simple(
            "pip",
            "pip cache",
            format!("{h}/Library/Caches/pip"),
            None,
            None,
            l("pip 下载缓存", "pip download cache"),
            true,
        ));
        things.extend(simple(
            "brew",
            "Homebrew cache",
            format!("{h}/Library/Caches/Homebrew"),
            Some("brew"),
            Some(&["brew", "cleanup", "--prune=all", "-s"]),
            l("Homebrew 下载过的安装包", "downloaded Homebrew bottles"),
            true,
        ));
        things.extend(simple(
            "cargo-registry",
            "Cargo registry",
            format!("{h}/.cargo/registry"),
            None,
            None,
            l(
                "crate 源码和压缩包，编译时会重新下载",
                "crate sources, re-downloaded when building",
            ),
            false,
        ));
        things.extend(simple(
            "puppeteer",
            "Puppeteer browsers",
            format!("{h}/.cache/puppeteer"),
            None,
            None,
            l(
                "Puppeteer 下载的浏览器，需要时会重新下载",
                "browsers downloaded by Puppeteer",
            ),
            false,
        ));
        if let Some(t) = pnpm_res {
            things.push(t);
        }
        if let Some(t) = npx_res {
            things.push(t);
        }
        if let Some(t) = sim_res {
            things.push(t);
        }
        if let Some(t) = dd_res {
            things.push(t);
        }
        if let Some(t) = docker_res {
            things.push(t);
        }
        things
    }

    // MARK: bun

    /// Newest change anywhere in the cache, from the index. A deep file rewritten this
    /// morning leaves the cache root's own mtime days old, so the root alone says nothing.
    /// Only mtime is used: ctime changes whenever an attribute is touched (even by ageing a
    /// fixture), so it cannot say whether somebody was working in the cache.
    fn bun_cache_changed(node: NodeID, tree: &ScanTree) -> Option<f64> {
        tree.newest(node)
    }

    /// `installed`, `project`, `cache_dir` and `running` stand in for bun, our project, bun's
    /// answer and `ps` when given, so the tests never ask the machine.
    pub(crate) fn bun(
        ctx: &RecognizeContext,
        installed: Option<bool>,
        project: Option<&str>,
        cache_dir: CacheAnswer<'_>,
        running: Programs<'_>,
    ) -> Option<Thing> {
        let path = format!("{}/.bun/install/cache", ctx.home);
        if ctx.is_off_limits(&path) {
            return None;
        }
        let node = ctx.tree.find(&path)?;
        if !ctx.tree.is_dir(node) {
            return None;
        }
        let bytes = ctx.tree.size(node);
        if bytes < 50_000_000 {
            return None;
        }
        let has_bun = installed.unwrap_or_else(|| shell::which("bun").is_some());
        let restore = l(
            "下次 bun install 时会重新下载",
            "downloaded again on the next bun install",
        );
        let title = l("bun 缓存", "bun cache");
        let project_dir = if has_bun {
            project.map(str::to_string).or_else(bun_project)
        } else {
            None
        };
        // A project without a readable manifest is not one: bun would fail on it exactly as
        // it fails in "/", so treat it as unknown and guide instead.
        let usable_project = project_dir
            .as_deref()
            .filter(|dir| is_readable_file(&format!("{dir}/package.json")));
        let resolved = usable_project.and_then(|dir| match cache_dir {
            Some(ask) => ask(dir),
            None => bun_cache_dir(dir, &[]),
        });
        let mut warnings: Vec<String> = Vec::new();
        let label = l("bun 下载缓存", "bun download cache");
        let mut item = if !has_bun {
            // Nothing to run: the folder is what `cache rm` would have deleted.
            let mut it = ReclaimItem::new(
                "cache:bun",
                label,
                Some(path.clone()),
                bytes,
                None,
                Tier::Regenerable,
                ReclaimAction::Delete { path: path.clone() },
                Some(restore),
                l(
                    "bun 没装，缓存是下载过的包，需要时会重新下载",
                    "bun is not installed; the folders hold downloaded packages, fetched again when needed",
                ),
                false,
            );
            it.target = Some(CommandTarget::BunCacheDelete {
                path: path.clone(),
                real: Some(CommandTarget::canonical(&path)),
                folder: FolderID::of(&path),
            });
            it
        } else {
            // Run from a project of ours, so bun never looks at one of the person's; and
            // only when bun resolves the same folder this item lists. The executor asks
            // again right before running it, in case the answer moved since.
            match (usable_project, resolved.as_deref()) {
                (Some(project_dir), Some(resolved)) if same_path(resolved, &path) => {
                    let mut it = ReclaimItem::new(
                        "cache:bun",
                        label,
                        Some(path.clone()),
                        bytes,
                        None,
                        Tier::Regenerable,
                        ReclaimAction::Command {
                            argv: vec!["bun".into(), "pm".into(), "cache".into(), "rm".into()],
                            cwd: Some(project_dir.to_string()),
                        },
                        Some(restore),
                        l(
                            "bun 下载缓存，需要时会重新下载",
                            "bun download cache, re-downloaded on demand",
                        ),
                        false,
                    );
                    it.target = Some(CommandTarget::BunCache {
                        project: project_dir.to_string(),
                        path: path.clone(),
                        real: Some(CommandTarget::canonical(resolved)),
                        folder: FolderID::of(&path),
                    });
                    it
                }
                _ => {
                    // bun's cache resolves somewhere else: the command would clear that folder, not
                    // the one listed, so only say how to do it by hand. Never ticked: it does nothing.
                    let where_ = resolved.as_deref().map(fmt::tilde).unwrap_or_else(|| {
                        l("别的位置（没查到）", "somewhere else (couldn't ask)")
                    });
                    ReclaimItem::new(
                        "cache:bun",
                        label,
                        Some(path.clone()),
                        bytes,
                        None,
                        Tier::Guide,
                        ReclaimAction::None,
                        None,
                        l(
                            &format!(
                                "bun 说缓存现在在 {where_}，不是这里，App 不去猜。确认后在一个项目目录里运行 `bun pm cache rm`"
                            ),
                            &format!(
                                "bun says its cache is {where_}, not here, and the app won't guess. Run `bun pm cache rm` inside a project"
                            ),
                        ) + l(
                            "；bun 没装的话，直接删掉这个文件夹也可以",
                            "; with bun gone, deleting this folder is fine too",
                        )
                        .as_str(),
                        false,
                    )
                }
            }
        };
        // Hard links to projects (bun links cached files into node_modules) free data only
        // when those go too: count what is not shared as the estimate. The scan cannot say
        // who holds the other side, so say it is a lower bound rather than a promise.
        let own = ctx.tree.node(node).t_alloc();
        if own < bytes {
            item.estimate = own;
            item.estimate_is_lower_bound = true;
            warnings.push(l(
                &format!(
                    "这是保守下界：其中 {} 与别处共享（硬链接或克隆），扫描看不出另一份引用在哪、会不会一起删，这部分能否腾出不确认",
                    fmt::bytes(bytes - own)
                ),
                &format!(
                    "a conservative lower bound: {} is shared with something else (hard links or clones); the scan can't tell where the other reference is or whether it goes too, so this part may not come back",
                    fmt::bytes(bytes - own)
                ),
            ));
        }
        // Fresh or busy caches are what people are still using; the executor skips a running
        // user, but the item must not be in the default plan either. A guiding item is never
        // ticked, and neither is one whose running processes can't be listed.
        let changed = Self::bun_cache_changed(node, ctx.tree);
        // Tick only on evidence: a known change time, older than the quiet period, somewhere
        // in the cache, and no program using it. Anything unknown stays unticked.
        let programs: Option<Vec<Program>> = match running {
            Some(list) => list(),
            None => guards::running_programs(),
        };
        if item.tier != Tier::Guide {
            if let Some(changed) = changed.filter(|c| ctx.now - c < QUIET_PERIOD) {
                warnings.push(guards::recent_note(changed, ctx.now));
            } else if let Some(programs) = programs {
                let real = CommandTarget::canonical(&path);
                if let Some(p) = guards::program_using(&path, &programs).or_else(|| {
                    (real != path)
                        .then(|| guards::program_using(&real, &programs))
                        .flatten()
                }) {
                    warnings.push(l(
                        &format!("{}（PID {}）正在用", p.summary(), p.pid),
                        &format!("in use by {} (PID {})", p.summary(), p.pid),
                    ));
                } else if changed.is_none() {
                    warnings.push(l(
                        "没有修改时间的证据，先不勾",
                        "no evidence of when it last changed, so it stays unticked",
                    ));
                } else {
                    item.preselected = true;
                }
            } else {
                warnings.push(l(
                    "没法确认有没有程序在用，先不勾",
                    "can't tell whether a program is using it, so it stays unticked",
                ));
            }
        }
        item.warnings = warnings;
        Some(thing(
            "cache:bun",
            ThingKind::DevCache,
            &title,
            Some(path),
            bytes,
            vec![item],
        ))
    }

    // MARK: uv

    pub(crate) fn uv(
        ctx: &RecognizeContext,
        venvs: &[VenvRef],
        preselected_venv_ids: &HashSet<String>,
        log: &dyn Fn(&str),
    ) -> Option<Thing> {
        let mut dir = format!("{}/.cache/uv", ctx.home);
        if shell::which("uv").is_some() {
            let r: ShellResult = shell::run_full(
                &["uv".into(), "cache".into(), "dir".into()],
                None,
                10.0,
                &[],
                &|| false,
            );
            let d = r.stdout.trim();
            if r.ok() && !d.is_empty() {
                dir = d.to_string();
            }
        }
        let node = ctx.tree.find(&dir)?;
        let bytes = ctx.tree.size(node);
        if bytes < 200_000_000 {
            return None;
        }
        let tree = ctx.tree;
        let mut items: Vec<ReclaimItem> = Vec::new();

        // Old-version buckets (simple-v22 next to simple-v27) are what prune always drops.
        let mut buckets: BTreeMap<String, Vec<(i64, NodeID)>> = BTreeMap::new();
        for c in tree.children(node) {
            let name = tree.name(c);
            let Some((prefix, v)) = name.rsplit_once("-v") else {
                continue;
            };
            let Ok(v) = v.parse::<i64>() else { continue };
            buckets.entry(prefix.to_string()).or_default().push((v, c));
        }
        let mut stale: u64 = 0;
        for vs in buckets.values() {
            if vs.len() > 1 {
                let max_v = vs.iter().map(|v| v.0).max().unwrap_or_default();
                stale += vs
                    .iter()
                    .filter(|(v, _)| *v < max_v)
                    .map(|(_, c)| tree.size(*c))
                    .sum::<u64>();
            }
        }
        let mut prune = ReclaimItem::new(
            "uv:prune",
            "uv cache prune",
            Some(dir.clone()),
            bytes,
            Some(stale),
            Tier::Regenerable,
            command(&["uv", "cache", "prune"]),
            None,
            l(
                "删除旧版本格式的缓存和没人引用的条目",
                "drops old-format buckets and unreferenced entries",
            ),
            true,
        );
        prune.estimate_is_lower_bound = true;

        // Real numbers need clone accounting: uv links files into venvs as APFS clones.
        log(&l(
            &format!("正在计算 uv 缓存和 {} 个 .venv 的共享数据…", venvs.len()),
            &format!(
                "Measuring data shared between the uv cache and {} venvs…",
                venvs.len()
            ),
        ));
        let mut roots: Vec<String> = Vec::with_capacity(venvs.len() + 1);
        roots.push(dir.clone());
        roots.extend(venvs.iter().map(|v| v.path.clone()));
        let acct = SharedAccounting::new(&roots);
        let cache_only = acct.as_ref().map(|a| a.freed(&HashSet::from([0])));
        let sleeping_idx: Vec<usize> = venvs
            .iter()
            .enumerate()
            .filter(|(_, v)| preselected_venv_ids.contains(&v.item_id))
            .map(|(i, _)| i + 1)
            .collect();
        let combo = acct.as_ref().map(|a| {
            a.freed(&HashSet::from_iter(
                std::iter::once(0).chain(sleeping_idx.iter().copied()),
            ))
        });
        let venv_own: u64 = sleeping_idx
            .iter()
            .map(|&i| {
                acct.as_ref()
                    .and_then(|a| a.own_bytes.get(i))
                    .copied()
                    .unwrap_or(0)
            })
            .sum();

        let mut clean = ReclaimItem::new(
            "uv:clean",
            "uv cache clean",
            Some(dir.clone()),
            bytes,
            Some(cache_only.map_or(bytes, |c| c.total())),
            Tier::Regenerable,
            command(&["uv", "cache", "clean"]),
            None,
            l(
                "清空整个 uv 缓存，以后装包会重新下载",
                "empties the whole uv cache; packages are re-downloaded later",
            ),
            false,
        );
        clean.covers = vec!["uv:prune".into()];
        if let Some(c) = cache_only.filter(|c| c.trapped > 0) {
            clean.warnings.push(l(
                &format!(
                    "其中 {} 被现有 .venv 克隆引用，单清缓存腾不出来",
                    fmt::bytes(c.trapped)
                ),
                &format!(
                    "{} is cloned into existing venvs and stays until they go too",
                    fmt::bytes(c.trapped)
                ),
            ));
        }
        items.push(prune);
        items.push(clean);

        if !sleeping_idx.is_empty()
            && let Some(combo) = combo
        {
            let sleeping_venvs: Vec<&VenvRef> =
                sleeping_idx.iter().map(|&i| &venvs[i - 1]).collect();
            let mut actions = vec![command(&["uv", "cache", "clean"])];
            actions.extend(sleeping_venvs.iter().map(|v| ReclaimAction::Delete {
                path: v.path.clone(),
            }));
            let mut it = ReclaimItem::new(
                "uv:combo",
                l(
                    &format!(
                        "uv cache clean + {} 个沉睡项目的 .venv",
                        sleeping_venvs.len()
                    ),
                    &format!(
                        "uv cache clean + {} sleeping-project venvs",
                        sleeping_venvs.len()
                    ),
                ),
                Some(dir.clone()),
                bytes
                    + sleeping_venvs
                        .iter()
                        .map(|v| ctx.size(&v.path))
                        .sum::<u64>(),
                Some(combo.total()),
                Tier::Regenerable,
                ReclaimAction::Compound { actions },
                Some(l("在各项目里运行 uv sync", "run uv sync in each project")),
                l(
                    "缓存和沉睡项目的环境一起清，克隆共享的数据才会真正释放",
                    "clearing the cache together with sleeping venvs frees the cloned data too",
                ),
                combo.total() > cache_only.map_or(0, |c| c.total()) + venv_own + 1_000_000_000,
            );
            it.covers = vec!["uv:prune".into(), "uv:clean".into()];
            it.covers
                .extend(sleeping_venvs.iter().map(|v| v.item_id.clone()));
            if combo.trapped > 0 {
                it.warnings.push(l(
                    &format!("仍有 {} 被活跃项目的 .venv 引用", fmt::bytes(combo.trapped)),
                    &format!(
                        "{} stays referenced by active venvs",
                        fmt::bytes(combo.trapped)
                    ),
                ));
            }
            let preselected = it.preselected;
            items.push(it);
            if preselected {
                items[0].preselected = false;
            }
        }
        let detail = cache_only.map(|c| {
            l(
                &format!(
                    "单清缓存实际腾出 {}；{} 与 .venv 共享",
                    fmt::bytes(c.total()),
                    fmt::bytes(c.trapped)
                ),
                &format!(
                    "clearing alone frees {}; {} is shared with venvs",
                    fmt::bytes(c.total()),
                    fmt::bytes(c.trapped)
                ),
            )
        });
        let mut t = thing(
            "cache:uv",
            ThingKind::DevCache,
            "uv cache",
            Some(dir),
            bytes,
            items,
        );
        t.detail = detail;
        Some(t)
    }

    // MARK: npx

    /// Packages npx installed to run them, one folder per install under ~/.npm/_npx.
    /// `npm cache clean` leaves them alone, and they pile up: each new release of a tool
    /// run with npx gets a folder of its own. One item per package, all its versions together.
    /// Left out: folders a running program uses (MCP servers often run this way) and
    /// folders from the last 7 days, which Clean Up would skip anyway.
    #[cfg(test)]
    pub(crate) fn npx(ctx: &RecognizeContext, base: Option<&str>) -> Option<Thing> {
        Self::npx_with_programs(ctx, base, None)
    }

    fn npx_with_programs(
        ctx: &RecognizeContext,
        base: Option<&str>,
        preloaded: Option<&[guards::Program]>,
    ) -> Option<Thing> {
        let base = base.map_or_else(|| format!("{}/.npm/_npx", ctx.home), str::to_string);
        let node = ctx.tree.find(&base)?;
        let total = ctx.tree.size(node);
        if total < 50_000_000 {
            return None;
        }
        let owned;
        let programs: &[guards::Program] = match preloaded {
            Some(p) => p,
            None => {
                owned = guards::running_programs()?;
                &owned
            }
        };
        struct Install {
            path: String,
            bytes: u64,
            version: Option<String>,
        }
        let mut packages: BTreeMap<String, Vec<Install>> = BTreeMap::new();
        let (mut running, mut recent) = (0, 0);
        let json = |p: &str| -> Option<serde_json::Value> {
            serde_json::from_slice(&std::fs::read(p).ok()?).ok()
        };
        for c in ctx.tree.children(node) {
            if ctx.tree.node(c).flags() & F_DIR == 0 {
                continue;
            }
            let path = ctx.tree.path(c);
            if guards::program_using(&path, programs).is_some() {
                running += 1;
                continue;
            }
            if guards::recent_change(&path, ctx.now).is_some() {
                recent += 1;
                continue;
            }
            let mut deps: Vec<String> = json(&format!("{path}/package.json"))
                .and_then(|j| {
                    j.get("dependencies")?
                        .as_object()
                        .map(|d| d.keys().cloned().collect())
                })
                .unwrap_or_default();
            deps.sort();
            let manifests: Vec<Option<serde_json::Value>> = deps
                .iter()
                .map(|d| json(&format!("{path}/node_modules/{d}/package.json")))
                .collect();
            // Named after what npx ran: the package with a command, when several were asked for.
            let main = manifests
                .iter()
                .position(|m| m.as_ref().is_some_and(|m| m.get("bin").is_some()))
                .unwrap_or(0);
            let name = if deps.is_empty() {
                l("（空）", "(empty)")
            } else if deps.len() > 1 {
                l(
                    &format!("{} 等 {} 个包", deps[main], deps.len()),
                    &format!("{} and {} more", deps[main], deps.len() - 1),
                )
            } else {
                deps[main].clone()
            };
            let version = if deps.is_empty() {
                None
            } else {
                manifests[main]
                    .as_ref()
                    .and_then(|m| m.get("version"))
                    .and_then(|v| v.as_str())
                    .map(String::from)
            };
            packages.entry(name).or_default().push(Install {
                path,
                bytes: ctx.tree.size(c),
                version,
            });
        }
        let restore = l(
            "下次用 npx 运行时会重新下载",
            "npx downloads it again the next time it runs",
        );
        let size = |installs: &[Install]| -> u64 { installs.iter().map(|i| i.bytes).sum() };
        let count = packages.len();
        // Packages under 10 MB share one row.
        let several_small = packages.values().filter(|v| size(v) < 10_000_000).count() > 1;
        let mut small: Vec<(String, Vec<Install>)> = Vec::new();
        if several_small {
            for (name, installs) in std::mem::take(&mut packages) {
                if size(&installs) < 10_000_000 {
                    small.push((name, installs));
                } else {
                    packages.insert(name, installs);
                }
            }
        }
        let mut items: Vec<ReclaimItem> = packages
            .iter()
            .map(|(name, installs)| {
                let bytes = size(installs);
                let mut versions: Vec<String> = installs
                    .iter()
                    .filter_map(|i| i.version.clone())
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect();
                versions.sort_by(|a, b| numeric_cmp(a, b));
                let list = if versions.is_empty() {
                    String::new()
                } else {
                    l("：", ": ") + versions.join(&l("、", ", ")).as_str()
                };
                let reason = if installs.len() == 1 {
                    l("npx 装来运行的包", "installed by npx to run it")
                        + versions
                            .first()
                            .map(|v| format!(" · {v}"))
                            .as_deref()
                            .unwrap_or("")
                } else if versions.len() == installs.len() {
                    l(
                        &format!("npx 装过 {} 个版本", installs.len()),
                        &format!("{} versions installed by npx", installs.len()),
                    ) + list.as_str()
                } else {
                    l(
                        &format!("npx 装过 {} 份", installs.len()),
                        &format!("installed {} times by npx", installs.len()),
                    ) + list.as_str()
                };
                let action = if installs.len() == 1 {
                    ReclaimAction::Delete {
                        path: installs[0].path.clone(),
                    }
                } else {
                    ReclaimAction::DeleteAll {
                        paths: installs.iter().map(|i| i.path.clone()).collect(),
                    }
                };
                ReclaimItem::new(
                    format!("npx:{name}"),
                    name.clone(),
                    Some(if installs.len() == 1 {
                        installs[0].path.clone()
                    } else {
                        base.clone()
                    }),
                    bytes,
                    None,
                    Tier::Regenerable,
                    action,
                    Some(restore.clone()),
                    reason,
                    true,
                )
            })
            .collect();
        if !small.is_empty() {
            let names: Vec<&str> = small.iter().map(|(n, _)| n.as_str()).collect();
            let mut paths: Vec<String> = small
                .iter()
                .flat_map(|(_, v)| v.iter().map(|i| i.path.clone()))
                .collect();
            paths.sort();
            items.push(ReclaimItem::new(
                "npx:small",
                l(
                    &format!("其他 {} 个小包", small.len()),
                    &format!("{} small packages", small.len()),
                ),
                Some(base.clone()),
                small.iter().map(|(_, v)| size(v)).sum(),
                None,
                Tier::Regenerable,
                ReclaimAction::DeleteAll { paths },
                Some(restore.clone()),
                names
                    .iter()
                    .take(6)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(&l("、", ", "))
                    + if names.len() > 6 { "…" } else { "" },
                true,
            ));
        }
        if items.is_empty() {
            return None;
        }
        let mut kept: Vec<String> = Vec::new();
        if running > 0 {
            kept.push(l(
                &format!("正在运行的 {running} 个"),
                &format!("{running} in use by a running program"),
            ));
        }
        if recent > 0 {
            kept.push(l(
                &format!("7 天内装的 {recent} 个"),
                &format!("{recent} installed in the last 7 days"),
            ));
        }
        let mut detail = l(
            &format!("{count} 个包，用 npx 运行时会重新下载"),
            &format!("{count} packages, downloaded again when npx runs them"),
        );
        if !kept.is_empty() {
            detail += &(l("；保留了", "; kept ") + kept.join(&l("、", ", ")).as_str());
        }
        items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
        let mut t = thing(
            "cache:npx",
            ThingKind::DevCache,
            l("npx 缓存", "npx cache"),
            Some(base),
            total,
            items,
        );
        t.detail = Some(detail);
        Some(t)
    }

    // MARK: Simulators

    pub(crate) fn simulators(ctx: &RecognizeContext) -> Option<Thing> {
        shell::which("xcrun")?;
        let r: ShellResult = shell::run_full(
            &[
                "xcrun".into(),
                "simctl".into(),
                "list".into(),
                "devices".into(),
                "--json".into(),
            ],
            None,
            30.0,
            &[],
            &|| false,
        );
        if !r.ok() {
            return None;
        }
        let json: serde_json::Value = serde_json::from_str(&r.stdout).ok()?;
        let devices = json.get("devices")?.as_object()?;
        let base = format!("{}/Library/Developer/CoreSimulator/Devices", ctx.home);
        let (mut unavailable, mut unavailable_count) = (0u64, 0usize);
        let mut stale: Vec<(String, u64)> = Vec::new();
        for list in devices.values() {
            for d in list.as_array().into_iter().flatten() {
                let Some(udid) = d.get("udid").and_then(|v| v.as_str()) else {
                    continue;
                };
                let bytes = ctx.size(&format!("{base}/{udid}"));
                if d.get("isAvailable") == Some(&serde_json::Value::Bool(false)) {
                    unavailable += bytes;
                    unavailable_count += 1;
                    continue;
                }
                let last = d
                    .get("lastBootedAt")
                    .and_then(|v| v.as_str())
                    .and_then(iso8601);
                let days = ctx.days_since(last).unwrap_or(i64::MAX);
                if days >= 180 && bytes >= 200_000_000 {
                    stale.push((udid.to_string(), bytes));
                }
            }
        }
        let mut items: Vec<ReclaimItem> = Vec::new();
        if unavailable_count > 0 && unavailable > 0 {
            items.push(ReclaimItem::new(
                "sim:unavailable",
                l(
                    &format!("{unavailable_count} 个不可用的模拟器"),
                    &format!("{unavailable_count} unavailable simulators"),
                ),
                None,
                unavailable,
                None,
                Tier::Regenerable,
                command(&["xcrun", "simctl", "delete", "unavailable"]),
                None,
                l(
                    "对应的系统版本已经不存在，无法再启动",
                    "their runtime is gone; they can't boot anymore",
                ),
                true,
            ));
        }
        if !stale.is_empty() {
            let total = stale.iter().map(|s| s.1).sum::<u64>();
            let mut argv: Vec<String> = vec!["xcrun".into(), "simctl".into(), "delete".into()];
            argv.extend(stale.iter().map(|s| s.0.clone()));
            items.push(ReclaimItem::new(
                "sim:stale",
                l(
                    &format!("{} 个半年没启动的模拟器", stale.len()),
                    &format!("{} simulators unused for 6 months", stale.len()),
                ),
                None,
                total,
                None,
                Tier::Regenerable,
                ReclaimAction::Command { argv, cwd: None },
                Some(l("Xcode 里可随时重新创建", "recreate any time in Xcode")),
                l(
                    "模拟器可以重建，但里面装的 App 和数据会丢",
                    "simulators can be recreated, but their apps and data are lost",
                ),
                false,
            ));
        }
        if items.is_empty() {
            return None;
        }
        let bytes = ctx.size(&base);
        Some(thing(
            "cache:simulators",
            ThingKind::DevCache,
            l("iOS 模拟器", "iOS Simulators"),
            Some(base),
            bytes,
            items,
        ))
    }

    // MARK: Xcode DerivedData

    pub(crate) fn derived_data(ctx: &RecognizeContext) -> Option<Thing> {
        let base = format!("{}/Library/Developer/Xcode/DerivedData", ctx.home);
        let node = ctx.tree.find(&base)?;
        let mut items: Vec<ReclaimItem> = Vec::new();
        for c in ctx.tree.children(node) {
            let path = ctx.tree.path(c);
            let bytes = ctx.tree.size(c);
            if bytes < 50_000_000 {
                continue;
            }
            let plist = crate::plist_util::load(Path::new(&format!("{path}/info.plist")));
            let ws = plist
                .as_ref()
                .and_then(|p| p.get("WorkspacePath"))
                .and_then(|p| p.as_str())
                .map(String::from);
            let gone = ws.as_deref().is_some_and(|ws| !crate::paths::exists(ws));
            let newest = ctx.tree.newest(c);
            let days = ctx.days_since(newest).unwrap_or(i64::MAX);
            items.push(ReclaimItem::new(
                format!("dd:{path}"),
                ws.as_deref()
                    .map(crate::paths::last_component)
                    .unwrap_or(ctx.tree.name(c))
                    .to_string(),
                Some(path.clone()),
                bytes,
                None,
                Tier::Regenerable,
                ReclaimAction::Delete { path: path.clone() },
                Some(l(
                    "Xcode 下次编译时重建",
                    "rebuilt by Xcode on the next build",
                )),
                if gone {
                    l("对应的工程已经不在了", "its project no longer exists")
                } else {
                    l(
                        &format!("Xcode 编译缓存，{}用过", fmt::ago(newest, ctx.now)),
                        &format!("Xcode build cache, last used {}", fmt::ago(newest, ctx.now)),
                    )
                },
                gone || days >= ctx.sleep_after_days,
            ));
        }
        if items.is_empty() {
            return None;
        }
        items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
        let bytes = ctx.tree.size(node);
        Some(thing(
            "cache:deriveddata",
            ThingKind::DevCache,
            "Xcode DerivedData",
            Some(base),
            bytes,
            items,
        ))
    }

    // MARK: Docker / OrbStack

    pub(crate) fn docker(_ctx: &RecognizeContext) -> Option<Thing> {
        shell::which("docker")?;
        let info = run(&["docker", "system", "df", "--format", "{{json .}}"], 8.0);
        if !info.ok() {
            return None;
        }
        let mut build_cache: u64 = 0;
        for line in info.stdout.split('\n') {
            let Ok(d) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(line)
            else {
                continue;
            };
            let Some(kind) = d.get("Type").and_then(|v| v.as_str()) else {
                continue;
            };
            if kind == "Build Cache" {
                build_cache = Self::parse_docker_size(
                    d.get("Reclaimable").and_then(|v| v.as_str()).unwrap_or(""),
                );
            }
        }
        let dangling = run(
            &[
                "docker",
                "images",
                "-f",
                "dangling=true",
                "--format",
                "{{.Size}}",
            ],
            8.0,
        );
        let dangling: u64 = dangling
            .stdout
            .split('\n')
            .map(Self::parse_docker_size)
            .sum();
        let mut items: Vec<ReclaimItem> = Vec::new();
        let note = l(
            "宿主机上的磁盘镜像会稍后才缩小，执行后实测",
            "the VM disk image on the Mac shrinks later; measured after running",
        );
        if build_cache > 50_000_000 {
            let mut it = ReclaimItem::new(
                "docker:builder",
                "docker builder prune",
                None,
                build_cache,
                None,
                Tier::Regenerable,
                command(&["docker", "builder", "prune", "-f"]),
                None,
                l(
                    "镜像构建缓存，下次构建会重新生成",
                    "image build cache, rebuilt on the next build",
                ),
                true,
            );
            it.warnings = vec![note.clone()];
            items.push(it);
        }
        if dangling > 50_000_000 {
            let mut it = ReclaimItem::new(
                "docker:dangling",
                l("悬空镜像", "dangling images"),
                None,
                dangling,
                None,
                Tier::Regenerable,
                command(&["docker", "image", "prune", "-f"]),
                None,
                l(
                    "没有标签、也没有容器在用的旧镜像层",
                    "untagged layers no container uses",
                ),
                true,
            );
            it.warnings = vec![note];
            items.push(it);
        }
        if items.is_empty() {
            return None;
        }
        let bytes = items.iter().map(|i| i.bytes).sum::<u64>();
        let mut t = thing(
            "cache:docker",
            ThingKind::DevCache,
            "Docker / OrbStack",
            None,
            bytes,
            items,
        );
        t.detail = Some(l(
            "不会运行 docker system prune：它会删掉停止的容器和本地构建的镜像",
            "never runs docker system prune: it deletes stopped containers and local images",
        ));
        Some(t)
    }

    pub(crate) fn parse_docker_size(s: &str) -> u64 {
        // "1.234GB", "512MB (40%)", "0B"
        let t = s.split(' ').find(|p| !p.is_empty()).unwrap_or(s);
        let units: [(&str, f64); 6] = [
            ("TB", 1e12),
            ("GB", 1e9),
            ("MB", 1e6),
            ("kB", 1e3),
            ("KB", 1e3),
            ("B", 1.),
        ];
        for (u, m) in units {
            if let Some(n) = t.strip_suffix(u) {
                return (n.parse::<f64>().unwrap_or(0.0) * m) as u64;
            }
        }
        0
    }
}

/// A thing holding exactly these items.
pub(crate) fn thing(
    id: impl Into<String>,
    kind: ThingKind,
    title: impl Into<String>,
    path: Option<String>,
    bytes: u64,
    items: Vec<ReclaimItem>,
) -> Thing {
    let mut t = Thing::new(id, kind, title, path, bytes);
    t.items = items;
    t
}

/// A tool's own cleanup command, run in no particular folder.
pub(crate) fn command(argv: &[&str]) -> ReclaimAction {
    ReclaimAction::Command {
        argv: argv.iter().map(|s| (*s).to_string()).collect(),
        cwd: None,
    }
}

/// `Shell.run(argv, timeout:)` in no particular folder.
pub(crate) fn run(argv: &[&str], timeout: f64) -> ShellResult {
    shell::run_full(
        &argv.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(),
        None,
        timeout,
        &[],
        &|| false,
    )
}

/// `FileManager.isReadableFile(atPath:)`.
fn is_readable_file(path: &str) -> bool {
    // SAFETY: plain access(2) call on a valid C string.
    sys::cs(path).is_some_and(|p| unsafe { libc::access(p.as_ptr(), libc::R_OK) == 0 })
}

/// `String.compare(_:options: .numeric)`: runs of digits compare as numbers, so "1.9" < "1.10".
fn numeric_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let (a, b) = (a.as_bytes(), b.as_bytes());
    // The significant digits of the run at `start`: its first non-zero digit and its end.
    let run = |s: &[u8], start: usize| {
        let mut end = start;
        while end < s.len() && s[end].is_ascii_digit() {
            end += 1;
        }
        ((start..end).find(|&k| s[k] != b'0').unwrap_or(end), end)
    };
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        if a[i].is_ascii_digit() && b[j].is_ascii_digit() {
            let (fa, ea) = run(a, i);
            let (fb, eb) = run(b, j);
            // Longer numbers are greater; equal ones spell the same digits.
            let ordered = (ea - fa)
                .cmp(&(eb - fb))
                .then_with(|| a[fa..ea].cmp(&b[fb..eb]))
                .then_with(|| (fa - i).cmp(&(fb - j)));
            if ordered != Ordering::Equal {
                return ordered;
            }
            i = ea;
            j = eb;
        } else if a[i] == b[j] {
            i += 1;
            j += 1;
        } else {
            return a[i].cmp(&b[j]);
        }
    }
    (a.len() - i).cmp(&(b.len() - j))
}

/// The date in what `simctl` prints, `2024-01-02T03:04:05.123Z`: GMT, with or without
/// fractional seconds, as `ISO8601DateFormatter` reads it.
fn iso8601(s: &str) -> Option<f64> {
    let cs = sys::cs(s)?;
    // SAFETY: a zeroed struct is a valid `tm` for strptime to fill.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: strptime reads the C string and fills the caller-owned struct it is given.
    let rest = unsafe { libc::strptime(cs.as_ptr(), c"%Y-%m-%dT%H:%M:%S".as_ptr(), &mut tm) };
    if rest.is_null() {
        return None;
    }
    // SAFETY: strptime returned a pointer into `cs`, which is still alive.
    let rest = unsafe { std::ffi::CStr::from_ptr(rest) }.to_str().ok()?;
    let (seconds, rest) = match rest.strip_prefix('.') {
        Some(f) => {
            let digits = f.bytes().take_while(u8::is_ascii_digit).count();
            let fraction: f64 = format!("0.{}", &f[..digits]).parse().ok()?;
            (fraction, &rest[1 + digits..])
        }
        None => (0.0, rest),
    };
    // A zone designator: Z, or hours and minutes from GMT.
    let offset = match rest.as_bytes() {
        [b'Z'] => 0.0,
        [sign, h1, h2, b':', m1, m2] | [sign, h1, h2, m1, m2] => {
            let two = |d: &[u8]| std::str::from_utf8(d).ok()?.parse::<f64>().ok();
            let sign = match sign {
                b'+' => 1.0,
                b'-' => -1.0,
                _ => return None,
            };
            sign * (two(&[*h1, *h2])? * 3600.0 + two(&[*m1, *m2])? * 60.0)
        }
        _ => return None,
    };
    // SAFETY: strptime filled `tm`; timegm only reads it.
    let secs = unsafe { libc::timegm(&mut tm) };
    Some(secs as f64 + seconds - offset)
}

/// Scratch folders for the recognizer tests; `app.rs` and `info.rs` use them too.
#[cfg(test)]
pub(crate) mod fx {
    use std::path::Path;

    use crate::fastscan::ScanOptions;
    use crate::fmt;
    use crate::tree::ScanTree;

    /// A scratch folder on the data volume (APFS, so hard links and clones work).
    pub(crate) struct Fixture {
        pub root: String,
        base: String,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    impl Fixture {
        pub(crate) fn new(name: &str) -> Fixture {
            use std::hash::{BuildHasher, Hasher};
            let id = std::collections::hash_map::RandomState::new()
                .build_hasher()
                .finish();
            let base = std::env::temp_dir()
                .join("smd-tests")
                .join(format!("{id:016x}"));
            let root = base.join(
                name.chars()
                    .filter(|c| c.is_alphabetic() || c.is_numeric())
                    .collect::<String>(),
            );
            std::fs::create_dir_all(&root).expect("fixture folder");
            let base = base.to_string_lossy().into_owned();
            Fixture {
                root: root.to_string_lossy().into_owned(),
                base,
            }
        }

        pub(crate) fn path(&self, rel: &str) -> String {
            format!("{}/{}", self.root, rel)
        }

        /// A file of `mb` megabytes of uncompressible bytes, or one holding `text`.
        pub(crate) fn file(
            &self,
            rel: &str,
            mb: usize,
            text: Option<&str>,
        ) -> std::io::Result<String> {
            use std::io::Write;
            let p = self.path(rel);
            std::fs::create_dir_all(Path::new(&p).parent().expect("parent"))?;
            let Some(text) = text else {
                let mut bytes = vec![0u8; mb.max(1) << 20];
                let mut x = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.as_nanos() as u64)
                    | 1;
                for block in bytes.chunks_mut(4096) {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    block[0] = (x & 0xff).max(1) as u8;
                }
                std::fs::File::create(&p)?.write_all(&bytes)?;
                return Ok(p);
            };
            std::fs::write(&p, text)?;
            Ok(p)
        }

        pub(crate) fn hardlink(&self, src: &str, dst: &str) {
            let (s, d) = (self.path(src), self.path(dst));
            std::fs::create_dir_all(Path::new(&d).parent().expect("parent")).expect("folder");
            let (cs, cd) = (
                crate::sys::cs(&s).expect("path"),
                crate::sys::cs(&d).expect("path"),
            );
            // SAFETY: plain link(2) call on valid C strings.
            assert_eq!(unsafe { libc::link(cs.as_ptr(), cd.as_ptr()) }, 0);
        }

        /// Makes everything look untouched for `days`.
        pub(crate) fn age(&self, days: i64) {
            let when = libc::timeval {
                tv_sec: fmt::now() as libc::time_t - days * 86400,
                tv_usec: 0,
            };
            let times = [when, when];
            let mut all = vec![self.root.clone()];
            let mut stack = vec![self.root.clone()];
            while let Some(d) = stack.pop() {
                for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                    let p = e.path();
                    let dir = e.file_type().is_ok_and(|t| t.is_dir());
                    all.push(p.to_string_lossy().into_owned());
                    if dir {
                        stack.push(p.to_string_lossy().into_owned());
                    }
                }
            }
            for p in all.iter().rev() {
                if let Some(c) = crate::sys::cs(p) {
                    // SAFETY: plain utimes call on valid C strings.
                    unsafe {
                        libc::utimes(c.as_ptr(), times.as_ptr());
                    }
                }
            }
        }

        pub(crate) fn scan(&self) -> ScanTree {
            ScanTree::scan(
                std::slice::from_ref(&self.root),
                None,
                &ScanOptions::default(),
                None,
                None,
            )
            .expect("scan")
        }

        /// Starts a program whose command line names `rel`, like an MCP server npx runs.
        pub(crate) fn running_program(&self, rel: &str) -> std::io::Result<std::process::Child> {
            self.file(rel, 0, Some(""))?;
            std::process::Command::new("/usr/bin/tail")
                .args(["-f", &self.path(rel)])
                .stdout(std::process::Stdio::null())
                .spawn()
        }
    }

    /// A program `Fixture::running_program` started; it is stopped when this goes out of scope.
    pub(crate) struct Running(Option<std::process::Child>);

    impl Running {
        pub(crate) fn spawn(child: std::process::Child) -> Running {
            Running(Some(child))
        }

        pub(crate) fn pid(&self) -> i32 {
            self.0.as_ref().map_or(0, |c| c.id() as i32)
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::fx::{Fixture, Running};
    use super::*;
    use crate::insights::ActivityIndex;
    use crate::model::RecognizeContext;
    use crate::paths;

    /// A context that looks everywhere, as of `now`, with `home` as the home folder.
    fn context<'a>(
        tree: &'a ScanTree,
        activity: &'a ActivityIndex,
        now: f64,
        home: &str,
    ) -> RecognizeContext<'a> {
        let mut c = RecognizeContext::new(tree, activity, now, 30, home.to_string());
        c.allow_any_path = true;
        c
    }

    /// A tool that always answers `cache`.
    fn clears(cache: &str) -> impl Fn(&str) -> Option<String> + '_ {
        move |_: &str| Some(cache.to_string())
    }

    fn none_running() -> impl Fn() -> Option<Vec<Program>> {
        || Some(Vec::new())
    }

    fn unknown_running() -> impl Fn() -> Option<Vec<Program>> {
        || None
    }

    fn is_command(action: &ReclaimAction, argv: &[&str], cwd: Option<&str>) -> bool {
        *action
            == ReclaimAction::Command {
                argv: argv.iter().map(|s| s.to_string()).collect(),
                cwd: cwd.map(str::to_string),
            }
    }

    #[test]
    fn npx_packages() {
        let f = Fixture::new("npx");
        fn install(f: &Fixture, hash: &str, dep: &str, version: &str) {
            f.file(
                &format!("npx/{hash}/package.json"),
                0,
                Some(&format!(r#"{{"dependencies":{{"{dep}":"*"}}}}"#)),
            )
            .unwrap();
            f.file(
                &format!("npx/{hash}/node_modules/{dep}/package.json"),
                0,
                Some(&format!(r#"{{"version":"{version}"}}"#)),
            )
            .unwrap();
            f.file(&format!("npx/{hash}/node_modules/{dep}/big.bin"), 20, None)
                .unwrap();
        }
        install(&f, "aaa", "cowsay", "1.6.0");
        install(&f, "bbb", "cowsay", "1.5.0");
        install(&f, "ccc", "some-mcp-server", "2.0.0");
        // Asked for several packages at once: named after the one with a command.
        f.file(
            "npx/ddd/package.json",
            0,
            Some(r#"{"dependencies":{"a-plugin":"*","the-tool":"*"}}"#),
        )
        .unwrap();
        f.file(
            "npx/ddd/node_modules/a-plugin/package.json",
            0,
            Some(r#"{"version":"1.0.0"}"#),
        )
        .unwrap();
        f.file(
            "npx/ddd/node_modules/the-tool/package.json",
            0,
            Some(r#"{"version":"3.1.0","bin":{"the-tool":"cli.js"}}"#),
        )
        .unwrap();
        f.file("npx/ddd/node_modules/the-tool/big.bin", 20, None)
            .unwrap();
        let server = Running::spawn(
            f.running_program("npx/ccc/node_modules/some-mcp-server/index.js")
                .unwrap(),
        );
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let later = RecognizeContext::new(
            &tree,
            &activity,
            fmt::now() + 30.0 * 86400.0,
            30,
            paths::home_dir(),
        );
        let t = DevCacheRecognizer::npx(&later, Some(&f.path("npx"))).unwrap();
        let cowsay = t.items.iter().find(|i| i.label == "cowsay").unwrap();
        assert_eq!(t.items.len(), 2); // the running one is left out
        assert!(
            t.items
                .iter()
                .any(|i| i.label.starts_with("the-tool ") && i.reason.contains("3.1.0"))
        );
        let ReclaimAction::DeleteAll { paths: removed } = &cowsay.action else {
            panic!("one item for both versions")
        };
        let removed: std::collections::HashSet<&String> = removed.iter().collect();
        assert_eq!(
            removed,
            std::collections::HashSet::from([&f.path("npx/aaa"), &f.path("npx/bbb")])
        );
        assert!(cowsay.reason.contains("1.5.0, 1.6.0") || cowsay.reason.contains("1.5.0、1.6.0"));
        assert!(cowsay.preselected);
        // Installed just now: Clean Up would skip them, so nothing is offered.
        assert!(
            DevCacheRecognizer::npx(
                &context(&tree, &activity, fmt::now(), &paths::home_dir()),
                Some(&f.path("npx"))
            )
            .is_none()
        );
        drop(server);
    }

    // MARK: bun cache

    /// The app is opened from Finder, so its working directory is "/", where bun's
    /// `pm cache rm` finds no package.json. It runs from a project of ours instead, and the
    /// item tells the executor which folder that command must still clear.
    #[test]
    fn bun_cache_runs_its_own_command_in_our_project() {
        let f = Fixture::new("bun_project");
        f.file(".bun/install/cache/some-package-1.0.0.tgz", 60, None)
            .unwrap();
        f.file("project/package.json", 0, Some(r#"{"private":true}"#))
            .unwrap();
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now() + 30.0 * 86400.0, &f.root);
        let (cache, project) = (f.path(".bun/install/cache"), f.path("project"));
        let (ask, running) = (clears(&cache), none_running());
        let t = DevCacheRecognizer::bun(&c, Some(true), Some(&project), Some(&ask), Some(&running))
            .unwrap();
        assert_eq!(t.id, "cache:bun");
        assert_eq!(t.items.len(), 1);
        let item = &t.items[0];
        assert!(is_command(
            &item.action,
            &["bun", "pm", "cache", "rm"],
            Some(&project)
        ));
        assert_eq!(
            item.target,
            Some(CommandTarget::BunCache {
                project: project.clone(),
                path: cache.clone(),
                real: Some(CommandTarget::canonical(&cache)),
                folder: FolderID::of(&cache),
            })
        );
        assert_eq!(item.tier, Tier::Regenerable);
        assert!(item.restore.is_some());
        assert!(item.preselected);
    }

    /// The cache was written just now: Clean Up would skip it, so it is not in the default
    /// plan and says why.
    #[test]
    fn bun_cache_is_not_preselected_while_fresh() {
        let f = Fixture::new("bun_fresh");
        f.file(".bun/install/cache/some-package-1.0.0.tgz", 60, None)
            .unwrap();
        f.file("project/package.json", 0, Some(r#"{"private":true}"#))
            .unwrap();
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now(), &f.root);
        let cache = f.path(".bun/install/cache");
        let (ask, running) = (clears(&cache), none_running());
        let item = &DevCacheRecognizer::bun(
            &c,
            Some(true),
            Some(&f.path("project")),
            Some(&ask),
            Some(&running),
        )
        .unwrap()
        .items[0];
        assert!(!item.preselected);
        assert!(!item.warnings.is_empty());
    }

    /// The root's own timestamp can be old while a package deep inside was rewritten today:
    /// the newest node in the cache decides, not the root alone.
    #[test]
    fn bun_cache_is_not_preselected_when_only_a_deep_file_is_new() {
        let f = Fixture::new("bun_deep");
        f.file("project/package.json", 0, Some(r#"{"private":true}"#))
            .unwrap();
        f.file(".bun/install/cache/pkg/a.tgz", 60, None).unwrap();
        f.age(30);
        f.file(".bun/install/cache/pkg/a.tgz", 60, None).unwrap(); // rewritten now, root untouched
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now(), &f.root);
        let cache = f.path(".bun/install/cache");
        let (ask, running) = (clears(&cache), none_running());
        let item = &DevCacheRecognizer::bun(
            &c,
            Some(true),
            Some(&f.path("project")),
            Some(&ask),
            Some(&running),
        )
        .unwrap()
        .items[0];
        assert!(!item.preselected);
        assert!(!item.warnings.is_empty());
    }

    /// A guiding item does nothing by itself, so it is never ticked, however old the cache is.
    #[test]
    fn bun_cache_guide_is_never_preselected() {
        let f = Fixture::new("bun_guide");
        f.file("project/package.json", 0, Some(r#"{"private":true}"#))
            .unwrap();
        f.file(".bun/install/cache/some-package-1.0.0.tgz", 60, None)
            .unwrap();
        f.age(30);
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now() + 30.0 * 86400.0, &f.root);
        let elsewhere = f.path("elsewhere");
        let (ask, running) = (clears(&elsewhere), none_running());
        let item = &DevCacheRecognizer::bun(
            &c,
            Some(true),
            Some(&f.path("project")),
            Some(&ask),
            Some(&running),
        )
        .unwrap()
        .items[0];
        assert_eq!(item.tier, Tier::Guide);
        assert_eq!(item.action, ReclaimAction::None);
        assert!(!item.preselected);
    }

    /// The project has no manifest, so bun can't be asked anything: guide, never tick.
    #[test]
    fn bun_cache_guides_without_a_usable_project() {
        let f = Fixture::new("bun_no_manifest");
        f.file(".bun/install/cache/some-package-1.0.0.tgz", 60, None)
            .unwrap();
        f.file("project/README.txt", 0, Some("no package.json"))
            .unwrap();
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now() + 30.0 * 86400.0, &f.root);
        let cache = f.path(".bun/install/cache");
        let ask = clears(&cache);
        let item =
            &DevCacheRecognizer::bun(&c, Some(true), Some(&f.path("project")), Some(&ask), None)
                .unwrap()
                .items[0];
        assert_eq!(item.tier, Tier::Guide);
        assert!(!item.preselected);
    }

    /// Can't list running programs: don't guess, leave it unticked and say why.
    #[test]
    fn bun_cache_is_not_preselected_when_running_programs_are_unknown() {
        let f = Fixture::new("bun_unknown");
        f.file("project/package.json", 0, Some(r#"{"private":true}"#))
            .unwrap();
        f.file(".bun/install/cache/some-package-1.0.0.tgz", 60, None)
            .unwrap();
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now() + 30.0 * 86400.0, &f.root);
        let cache = f.path(".bun/install/cache");
        let (ask, running) = (clears(&cache), unknown_running());
        let item = &DevCacheRecognizer::bun(
            &c,
            Some(true),
            Some(&f.path("project")),
            Some(&ask),
            Some(&running),
        )
        .unwrap()
        .items[0];
        assert!(!item.preselected);
        assert!(
            item.warnings
                .iter()
                .any(|w| w.contains("没法确认") || w.contains("can't tell"))
        );
    }

    /// A program running from the cache is using it: not in the default plan either.
    #[test]
    fn bun_cache_is_not_preselected_while_in_use() {
        let f = Fixture::new("bun_in_use");
        f.file(".bun/install/cache/some-package-1.0.0.tgz", 60, None)
            .unwrap();
        let server = Running::spawn(f.running_program(".bun/install/cache/in-use.js").unwrap());
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now() + 30.0 * 86400.0, &f.root);
        let item = &DevCacheRecognizer::bun(&c, Some(false), None, None, None)
            .unwrap()
            .items[0];
        assert!(!item.preselected);
        assert!(
            item.warnings
                .iter()
                .any(|w| w.contains("PID") || w.contains(&server.pid().to_string()))
        );
        drop(server);
    }

    /// Nothing to run: the folder is deleted, as the command would have.
    #[test]
    fn bun_cache_is_deleted_when_bun_is_missing() {
        let f = Fixture::new("bun_missing");
        f.file(".bun/install/cache/some-package-1.0.0.tgz", 60, None)
            .unwrap();
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now() + 30.0 * 86400.0, &f.root);
        let running = none_running();
        let item = &DevCacheRecognizer::bun(&c, Some(false), None, None, Some(&running))
            .unwrap()
            .items[0];
        let cache = f.path(".bun/install/cache");
        assert_eq!(
            item.action,
            ReclaimAction::Delete {
                path: cache.clone()
            }
        );
        assert_eq!(
            item.target,
            Some(CommandTarget::BunCacheDelete {
                path: cache.clone(),
                real: Some(CommandTarget::canonical(&cache)),
                folder: FolderID::of(&cache)
            })
        );
        assert!(item.preselected);
    }

    /// bun links cached files into projects: deleting the cache frees only the part no
    /// project still holds, and the item says its estimate is a conservative lower bound.
    #[test]
    fn bun_cache_estimate_excludes_shared_data() {
        let f = Fixture::new("bun_shared");
        f.file(".bun/install/cache/shared.bin", 120, None).unwrap();
        f.hardlink(
            ".bun/install/cache/shared.bin",
            "project/node_modules/shared.bin",
        );
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now() + 30.0 * 86400.0, &f.root);
        let item = &DevCacheRecognizer::bun(&c, Some(false), None, None, None)
            .unwrap()
            .items[0];
        assert!(item.estimate < item.bytes);
        assert!(item.estimate_is_lower_bound);
        assert!(
            item.warnings
                .iter()
                .any(|w| w.contains("下界") || w.contains("lower bound"))
        );
    }

    /// A folder the recognizer must not read (privacy): not listed at all.
    #[test]
    fn bun_cache_off_limits_is_skipped() {
        let f = Fixture::new("bun_off_limits");
        f.file(".bun/install/cache/some-package-1.0.0.tgz", 60, None)
            .unwrap();
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let mut c = context(&tree, &activity, fmt::now(), &f.root);
        c.off_limits = vec![f.path(".bun")];
        let cache = f.path(".bun/install/cache");
        let ask = clears(&cache);
        assert!(
            DevCacheRecognizer::bun(&c, Some(true), Some(&f.path("project")), Some(&ask), None)
                .is_none()
        );
    }

    /// `env -i` with only what bun needs: the tests below must not inherit the machine's
    /// HOME, $BUN_INSTALL or bunfig, or a bug here could clear a real cache.
    fn bun_env(home: &str, bun: &str, extra: &[(&str, &str)]) -> Vec<String> {
        let mut e = vec![
            format!("HOME={home}"),
            format!(
                "PATH=/usr/bin:/bin:/usr/sbin:/sbin:{}",
                paths::deleting_last(bun)
            ),
        ];
        let mut extra: Vec<(&str, &str)> = extra.to_vec();
        extra.sort();
        e.extend(extra.iter().map(|(k, v)| format!("{k}={v}")));
        e
    }

    /// The command's target is the cache bun resolves from its environment: run from a
    /// project of ours, with an empty environment and an isolated home, it clears exactly
    /// that one and leaves another cache alone. bun is asked first, and the test aborts if
    /// the answer is not the fixture folder: checking after `rm` would be too late.
    #[test]
    fn bun_cache_rm_clears_only_the_listed_cache() {
        let Some(bun) = shell::which("bun") else {
            eprintln!("bun is not installed: skipped");
            return;
        };
        let f = Fixture::new("bun_rm");
        f.file("home/.bun/install/cache/some-package-1.0.0.tgz", 1, None)
            .unwrap();
        f.file("other/.bun/install/cache/keep.tgz", 1, None)
            .unwrap();
        f.file("project/package.json", 0, Some(r#"{"private":true}"#))
            .unwrap();
        let listed = f.path("home/.bun/install/cache");
        let mut env = vec!["/usr/bin/env".to_string(), "-i".into()];
        env.extend(bun_env(&f.path("home"), &bun, &[]));
        let mut ask = env.clone();
        ask.extend([bun.clone(), "pm".into(), "cache".into()]);
        let ask = shell::run_full(&ask, Some(&f.path("project")), 60.0, &[], &|| false);
        assert!(ask.ok(), "bun pm cache: {}", ask.stderr);
        let resolved = ask.stdout.trim();
        // Abort before `rm` unless bun names exactly the fixture folder we intend to clear.
        assert!(
            same_path(resolved, &listed),
            "bun resolves {resolved}, expected {listed}"
        );
        let mut rm = env;
        rm.extend([bun, "pm".into(), "cache".into(), "rm".into()]);
        let r = shell::run_full(&rm, Some(&f.path("project")), 60.0, &[], &|| false);
        assert!(r.ok(), "bun pm cache rm: {}", r.stderr);
        assert!(!paths::exists(
            &f.path("home/.bun/install/cache/some-package-1.0.0.tgz")
        ));
        assert!(paths::exists(&f.path("other/.bun/install/cache/keep.tgz")));
    }

    /// $BUN_INSTALL sends the same command to `$BUN_INSTALL/install/cache`, not the folder
    /// the item lists: that is why the recognizer guides instead of running it there.
    #[test]
    fn bun_cache_rm_follows_custom_bun_install() {
        let Some(bun) = shell::which("bun") else {
            eprintln!("bun is not installed: skipped");
            return;
        };
        let f = Fixture::new("bun_custom");
        f.file("listed/.bun/install/cache/listed.tgz", 1, None)
            .unwrap();
        f.file("custom/install/cache/elsewhere.tgz", 1, None)
            .unwrap();
        f.file("project/package.json", 0, Some(r#"{"private":true}"#))
            .unwrap();
        let custom = f.path("custom");
        let mut env = vec!["/usr/bin/env".to_string(), "-i".into()];
        env.extend(bun_env(
            &f.path("listed"),
            &bun,
            &[("BUN_INSTALL", custom.as_str())],
        ));
        let mut ask = env.clone();
        ask.extend([bun.clone(), "pm".into(), "cache".into()]);
        let ask = shell::run_full(&ask, Some(&f.path("project")), 60.0, &[], &|| false);
        assert!(ask.ok(), "bun pm cache: {}", ask.stderr);
        let resolved = ask.stdout.trim();
        // Not just "anything but the default": it has to be exactly this fixture's cache.
        let expected = f.path("custom/install/cache");
        assert!(
            same_path(resolved, &expected),
            "bun resolves {resolved}, expected {expected}"
        );
        let mut rm = env;
        rm.extend([bun, "pm".into(), "cache".into(), "rm".into()]);
        let r = shell::run_full(&rm, Some(&f.path("project")), 60.0, &[], &|| false);
        assert!(r.ok(), "bun pm cache rm: {}", r.stderr);
        assert!(!paths::exists(
            &f.path("custom/install/cache/elsewhere.tgz")
        ));
        assert!(paths::exists(
            &f.path("listed/.bun/install/cache/listed.tgz")
        ));
    }

    /// bun's own answer decides whether `cache rm` clears the folder the item lists: the
    /// default resolves to it, $BUN_INSTALL resolves to another one.
    #[test]
    fn bun_cache_dir_is_what_bun_says() {
        let Some(bun) = shell::which("bun") else {
            eprintln!("bun is not installed: skipped");
            return;
        };
        let f = Fixture::new("bun_dir");
        f.file("home/.bun/install/cache/p.tgz", 1, None).unwrap();
        f.file("project/package.json", 0, Some(r#"{"private":true}"#))
            .unwrap();
        let listed = f.path("home/.bun/install/cache");
        let mut base = vec!["/usr/bin/env".to_string(), "-i".into()];
        base.extend(bun_env(&f.path("home"), &bun, &[]));
        let mut ask = base.clone();
        ask.extend([bun.clone(), "pm".into(), "cache".into()]);
        let ask = shell::run_full(&ask, Some(&f.path("project")), 60.0, &[], &|| false);
        assert!(ask.ok(), "bun pm cache: {}", ask.stderr);
        let resolved = ask.stdout.trim();
        // The default has to be exactly the fixture folder, not merely "some path".
        assert!(
            same_path(resolved, &listed),
            "bun resolves {resolved}, expected {listed}"
        );
        let mut again = base;
        again.extend([
            format!("BUN_INSTALL={}", f.path("custom")),
            bun,
            "pm".into(),
            "cache".into(),
        ]);
        let again = shell::run_full(&again, Some(&f.path("project")), 60.0, &[], &|| false);
        assert!(again.ok(), "bun pm cache: {}", again.stderr);
        assert!(!same_path(again.stdout.trim(), &listed));
    }

    /// Only the whole cache's timestamps can justify a tick: the folder's own mtime is put
    /// back 30 days, but its ctime is "now", which `Guards.recentChange` reads. A tick here
    /// proves the decision comes from the index's newest node, not the folder alone.
    #[test]
    fn bun_cache_is_preselected_when_the_whole_cache_is_old() {
        let f = Fixture::new("bun_old");
        f.file("project/package.json", 0, Some(r#"{"private":true}"#))
            .unwrap();
        f.file(".bun/install/cache/pkg/a.tgz", 60, None).unwrap();
        f.age(30);
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now(), &f.root);
        let running = none_running();
        let item = &DevCacheRecognizer::bun(&c, Some(false), None, None, Some(&running))
            .unwrap()
            .items[0];
        assert!(item.preselected);
    }

    /// A large regular file named `cache` is not a cache folder: it is never listed.
    #[test]
    fn bun_cache_ignores_a_plain_file_named_cache() {
        let f = Fixture::new("bun_plain_file");
        f.file(".bun/install/cache", 60, None).unwrap();
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now(), &f.root);
        let running = none_running();
        assert!(DevCacheRecognizer::bun(&c, Some(false), None, None, Some(&running)).is_none());
    }

    /// No change time in the index and the folder itself unreadable: no evidence, no tick.
    #[test]
    fn bun_cache_is_not_preselected_without_a_change_time() {
        let f = Fixture::new("bun_no_time");
        f.file("project/package.json", 0, Some(r#"{"private":true}"#))
            .unwrap();
        f.file(".bun/install/cache/pkg/a.tgz", 60, None).unwrap();
        let tree = f.scan();
        let node = tree.find(&f.path(".bun/install/cache")).unwrap();
        tree.node(node).set_t_newest(0);
        std::fs::remove_dir_all(f.path(".bun/install/cache")).unwrap();
        let activity = ActivityIndex::new();
        let c = context(&tree, &activity, fmt::now(), &f.root);
        let running = none_running();
        let item = &DevCacheRecognizer::bun(&c, Some(false), None, None, Some(&running))
            .unwrap()
            .items[0];
        assert!(!item.preselected);
        assert!(
            item.warnings
                .iter()
                .any(|w| w.contains("修改时间") || w.contains("when it last changed"))
        );
    }
}
