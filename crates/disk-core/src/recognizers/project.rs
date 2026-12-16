//! Projects (git repos or package manifests) and the build artifacts their tools can rebuild.

use std::collections::{BTreeMap, HashSet};

use crate::fastscan::{
    F_COLLAPSED, F_DIR, F_PACKAGE, M_CACHEDIR_TAG, M_CARGO_TOML, M_CMAKE, M_GEMFILE, M_GIT,
    M_GO_MOD, M_GRADLE, M_LOCK_BUN, M_LOCK_NPM, M_LOCK_PNPM, M_LOCK_POETRY, M_LOCK_UV, M_LOCK_YARN,
    M_PACKAGE_JSON, M_PACKAGE_SWIFT, M_POM_XML, M_PUBSPEC, M_PYPROJECT, M_PYVENV_CFG,
    M_REQUIREMENTS, M_SETUP_PY, M_XCODEPROJ,
};
use crate::fmt::{self, l};
use crate::insights::ActivitySignal;
use crate::model::{ReclaimAction, ReclaimItem, RecognizeContext, Thing, ThingKind, Tier};
use crate::paths;
use crate::shell;
use crate::tree::{NodeID, ScanTree};

/// A Python virtualenv found inside a project; the uv plan combines these with the uv cache.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VenvRef {
    pub path: String,
    pub project: String,
    pub sleeping: bool,
    pub item_id: String,
}

/// Finds projects (git repos or package manifests) and their rebuildable artifacts.
pub struct ProjectRecognizer;

/// One rebuildable folder of a project.
#[derive(Clone)]
struct Artifact {
    node: NodeID,
    kind: String,
    restore: Option<String>,
    /// Evidence is good enough to preselect.
    strong: bool,
    warnings: Vec<String>,
    /// Only ecosystem evidence so far: git must ignore it and track nothing in it.
    needs_git_check: bool,
}

struct Project {
    node: NodeID,
    path: String,
    artifacts: Vec<Artifact>,
    small_caches: Vec<NodeID>,
    newest_source: i64,
}

#[derive(Clone, Copy, Default)]
struct GitStatus {
    ignored: bool,
    tracked: bool,
}

impl ProjectRecognizer {
    pub const MANIFEST_MASK: u32 = M_GIT
        | M_PACKAGE_JSON
        | M_PYPROJECT
        | M_CARGO_TOML
        | M_GO_MOD
        | M_PACKAGE_SWIFT
        | M_XCODEPROJ
        | M_POM_XML
        | M_GRADLE
        | M_SETUP_PY
        | M_GEMFILE
        | M_PUBSPEC
        | M_CMAKE;

    const SMALL_CACHE_NAMES: [&str; 4] =
        ["__pycache__", ".mypy_cache", ".pytest_cache", ".ruff_cache"];
    const JS_BUILD_CACHES: [&str; 6] = [
        ".next",
        ".nuxt",
        ".turbo",
        ".svelte-kit",
        ".parcel-cache",
        ".angular",
    ];
    const GENERIC_OUTPUTS: [&str; 3] = ["build", "dist", "out"];

    pub fn recognize(ctx: &RecognizeContext) -> (Vec<Thing>, Vec<VenvRef>) {
        let tree = ctx.tree;
        let home = &ctx.home;
        let mut projects: BTreeMap<NodeID, Project> = BTreeMap::new();

        // Walk with an explicit stack that carries the owning project.
        // When restricted to the home folder, start directly at `home` to avoid materializing
        // paths for hundreds of thousands of system/Library directories.
        let home_node = (!ctx.allow_any_path).then(|| tree.find(home)).flatten();
        let mut stack: Vec<(NodeID, Option<NodeID>)> = match home_node {
            Some(hn) => vec![(hn, None)],
            None => tree
                .children(ScanTree::ROOT)
                .into_iter()
                .map(|c| (c, None))
                .collect(),
        };
        while let Some((i, mut owner)) = stack.pop() {
            let n = tree.node(i);
            if n.flags() & F_DIR == 0 {
                if let Some(o) = owner {
                    Self::bump_source(projects.get_mut(&o).expect("owner is a project"), n.mtime());
                }
                continue;
            }
            let name = tree.name(i);
            // Fast name-based exclusions before reconstructing the full path string.
            if !ctx.allow_any_path && home_node.is_some() && Some(i) != home_node {
                if name.starts_with('.') && name != ".git" {
                    continue;
                }
                if tree.parent(i) == home_node && name == "Library" {
                    continue;
                }
            }
            let path = tree.path(i);
            if !ctx.allow_any_path && Self::is_excluded(&path, home) {
                continue;
            }
            if ctx.is_off_limits(&path) {
                continue;
            }
            // bun's global packages (~/.bun/install/global), e.g. moved to an external disk:
            // its node_modules are installed tools, not a project's dependencies.
            if path.ends_with("/bun/install/global") {
                continue;
            }

            if let Some(o) = owner
                && let Some(art) = Self::artifact(tree, i, name, &projects[&o])
            {
                let p = projects.get_mut(&o).expect("owner is a project");
                if Self::SMALL_CACHE_NAMES.contains(&name) {
                    p.small_caches.push(i);
                } else {
                    p.artifacts.push(art);
                }
                continue; // never look inside artifacts
            }
            if n.flags() & F_COLLAPSED != 0 {
                if let Some(o) = owner
                    && name == ".git"
                {
                    Self::bump_source(
                        projects.get_mut(&o).expect("owner is a project"),
                        n.t_newest(),
                    );
                }
                continue;
            }
            let is_git = n.markers() & M_GIT != 0;
            // A scan root (a whole disk) is never a project itself.
            if path != *home
                && tree.parent(i) != Some(ScanTree::ROOT)
                && (is_git || (owner.is_none() && n.markers() & Self::MANIFEST_MASK != 0))
            {
                projects.insert(
                    i,
                    Project {
                        node: i,
                        path: path.clone(),
                        artifacts: Vec::new(),
                        small_caches: Vec::new(),
                        newest_source: 0,
                    },
                );
                owner = Some(i);
            }
            if let Some(o) = owner {
                Self::bump_source(projects.get_mut(&o).expect("owner is a project"), n.mtime());
            }
            stack.extend(tree.children(i).into_iter().map(|c| (c, owner)));
        }

        // git checks cost two subprocesses each: only for artifacts big enough to list, in parallel.
        let mut checks: Vec<(NodeID, String, String)> = Vec::new(); // (node, path, project)
        for p in projects.values() {
            for a in &p.artifacts {
                if a.needs_git_check && tree.size(a.node) >= 1_000_000 {
                    checks.push((a.node, tree.path(a.node), p.path.clone()));
                }
            }
        }
        let git_results = Self::git_statuses(&checks);

        let all_paths: HashSet<String> = projects.values().map(|p| p.path.clone()).collect();
        let mut project_activity = ctx.activity.batch_project_activity(&all_paths);
        let mut things: Vec<Thing> = Vec::new();
        let mut venvs: Vec<VenvRef> = Vec::new();
        for p in projects.values() {
            if p.artifacts.is_empty() && p.small_caches.is_empty() {
                continue;
            }
            let mut activity = project_activity.remove(&p.path);
            if p.newest_source > 0 {
                let d = p.newest_source as f64;
                if activity.as_ref().is_none_or(|a| d > a.date) {
                    activity = Some(ActivitySignal {
                        date: d,
                        source: l("文件改动", "file changes"),
                    });
                }
            }
            let days = ctx
                .days_since(activity.as_ref().map(|a| a.date))
                .unwrap_or(i64::MAX);
            let sleeping = days >= ctx.sleep_after_days;
            let mut items: Vec<ReclaimItem> = Vec::new();
            for a in &p.artifacts {
                let n = tree.node(a.node);
                let path = tree.path(a.node);
                let mut a = a.clone();
                if a.needs_git_check {
                    let Some(g) = git_results.get(&a.node) else {
                        continue;
                    }; // too small to list
                    a = Self::git_checked(&a, *g);
                }
                let recent = n.t_newest() > 0 && (ctx.now - n.t_newest() as f64) < 7.0 * 86400.0;
                let mut item = ReclaimItem::new(
                    format!("art:{path}"),
                    a.kind.clone(),
                    Some(path.clone()),
                    tree.size(a.node),
                    Some(n.t_alloc()),
                    Tier::Regenerable,
                    ReclaimAction::Delete { path: path.clone() },
                    a.restore.clone(),
                    Self::reason(&a.kind),
                    sleeping && a.strong && !recent,
                );
                item.warnings = a.warnings.clone();
                if n.t_shared() > 0 {
                    item.estimate_is_lower_bound = true;
                }
                if item.estimate < 1_000_000 {
                    item.preselected = false;
                    if n.t_shared() > 0 {
                        item.warnings.push(l(
                            "数据几乎都和别处共享（如 pnpm store），单删腾不出空间",
                            "nearly all data is shared (e.g. with the pnpm store); deleting this alone frees nothing",
                        ));
                    }
                }
                if a.needs_git_check && !a.strong {
                    continue; // not a build output after all
                }
                if item.bytes < 1_000_000 {
                    continue;
                }
                if recent {
                    let d = fmt::stamp(n.t_newest() as f64, ctx.now);
                    item.warnings.push(l(
                        &format!("{d} 还有改动，所以没预选"),
                        &format!("changed {d}, so not preselected"),
                    ));
                }
                if a.kind == "venv" {
                    venvs.push(VenvRef {
                        path: path.clone(),
                        project: p.path.clone(),
                        sleeping,
                        item_id: item.id.clone(),
                    });
                }
                items.push(item);
            }
            let small_bytes: u64 = p.small_caches.iter().map(|&c| tree.size(c)).sum();
            if small_bytes >= 1 << 20 {
                let paths: Vec<String> = p.small_caches.iter().map(|&c| tree.path(c)).collect();
                items.push(ReclaimItem::new(
                    format!("pycache:{}", p.path),
                    l(
                        &format!("Python 缓存 ×{}", paths.len()),
                        &format!("Python caches ×{}", paths.len()),
                    ),
                    None,
                    small_bytes,
                    None,
                    Tier::Regenerable,
                    ReclaimAction::DeleteAll { paths },
                    None,
                    l("运行时自动重建", "rebuilt automatically when code runs"),
                    sleeping,
                ));
            }
            let reclaim: u64 = items.iter().map(|i| i.bytes).sum();
            if reclaim < 20_000_000 {
                continue;
            }
            items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
            things.push(Thing {
                id: format!("project:{}", p.path),
                kind: ThingKind::Project,
                title: paths::last_component(&p.path).to_string(),
                path: Some(p.path.clone()),
                bytes: tree.size(p.node),
                last_active: activity.as_ref().map(|a| a.date),
                activity_source: activity.as_ref().map(|a| a.source.clone()),
                detail: sleeping.then(|| {
                    if days == i64::MAX {
                        l("沉睡 很久", "asleep for a long time")
                    } else {
                        l(
                            &format!("沉睡 {days} 天"),
                            &format!("asleep for {days} days"),
                        )
                    }
                }),
                items,
            });
        }

        things.sort_by_key(|t| std::cmp::Reverse(t.reclaimable()));
        (things, venvs)
    }

    fn bump_source(p: &mut Project, t: i64) {
        if t > p.newest_source {
            p.newest_source = t;
        }
    }

    fn is_excluded(path: &str, home: &str) -> bool {
        if path == crate::firmlinks::DATA_ROOT || path == "/" || path == "/Users" {
            return false;
        }
        if !path.starts_with("/Users/") {
            return true;
        }
        if let Some(rel) = path.strip_prefix(&format!("{home}/")) {
            return rel.starts_with('.') || rel.starts_with("Library");
        }
        false
    }

    /// Lock markers from the artifact's directory up to the project root (monorepos keep one at the top).
    fn locks(tree: &ScanTree, dir: NodeID, root: NodeID) -> u32 {
        let mut m: u32 = 0;
        let mut cur = Some(dir);
        while let Some(c) = cur {
            m |= tree.node(c).markers();
            if c == root {
                break;
            }
            cur = tree.parent(c);
        }
        m
    }

    fn artifact(tree: &ScanTree, i: NodeID, name: &str, owner: &Project) -> Option<Artifact> {
        let n = tree.node(i);
        let parent = tree.parent(i)?;
        let pm = tree.node(parent).markers();
        if n.flags() & F_PACKAGE != 0 {
            return None;
        }

        if Self::SMALL_CACHE_NAMES.contains(&name) {
            return Some(Artifact {
                node: i,
                kind: name.to_string(),
                restore: None,
                strong: true,
                warnings: Vec::new(),
                needs_git_check: false,
            });
        }
        if name == "node_modules" && pm & M_PACKAGE_JSON != 0 {
            let m = Self::locks(tree, parent, owner.node);
            let restore = if m & M_LOCK_PNPM != 0 {
                "pnpm install"
            } else if m & M_LOCK_BUN != 0 {
                "bun install"
            } else if m & M_LOCK_YARN != 0 {
                "yarn install"
            } else if m & M_LOCK_NPM != 0 {
                "npm ci"
            } else {
                "npm install"
            };
            let locked = m & (M_LOCK_PNPM | M_LOCK_BUN | M_LOCK_YARN | M_LOCK_NPM) != 0;
            let mut a = Artifact {
                node: i,
                kind: "node_modules".to_string(),
                restore: Some(restore.to_string()),
                strong: locked,
                warnings: Vec::new(),
                needs_git_check: false,
            };
            if !locked {
                a.warnings.push(l(
                    "没有锁文件，重装后的版本可能不同",
                    "no lockfile: reinstall may resolve different versions",
                ));
            }
            return Some(a);
        }
        if n.markers() & M_PYVENV_CFG != 0 {
            let m = Self::locks(tree, parent, owner.node);
            let rel = name;
            let restore = if m & M_LOCK_UV != 0 {
                "uv sync".to_string()
            } else if m & M_LOCK_POETRY != 0 {
                "poetry install".to_string()
            } else if m & M_PYPROJECT != 0 {
                "uv sync".to_string()
            } else if m & M_REQUIREMENTS != 0 {
                format!("python3 -m venv {rel} && {rel}/bin/pip install -r requirements.txt")
            } else {
                format!("python3 -m venv {rel}")
            };
            let locked = m & (M_LOCK_UV | M_LOCK_POETRY) != 0;
            let mut a = Artifact {
                node: i,
                kind: "venv".to_string(),
                restore: Some(restore),
                strong: locked,
                warnings: Vec::new(),
                needs_git_check: false,
            };
            if !locked {
                a.warnings.push(l(
                    "没有 uv.lock / poetry.lock，重建的依赖版本可能不同",
                    "no uv.lock / poetry.lock: rebuilt versions may differ",
                ));
            }
            return Some(a);
        }
        if name == "target"
            && (n.markers() & M_CACHEDIR_TAG != 0 || pm & (M_CARGO_TOML | M_POM_XML) != 0)
        {
            let restore = if pm & M_POM_XML != 0 {
                "mvn package"
            } else {
                "cargo build"
            };
            return Some(Artifact {
                node: i,
                kind: "target".to_string(),
                restore: Some(restore.to_string()),
                strong: n.markers() & M_CACHEDIR_TAG != 0 || pm & M_CARGO_TOML != 0,
                warnings: Vec::new(),
                needs_git_check: false,
            });
        }
        if Self::JS_BUILD_CACHES.contains(&name) && pm & M_PACKAGE_JSON != 0 {
            return Some(Artifact {
                node: i,
                kind: name.to_string(),
                restore: Some("npm run build".to_string()),
                strong: true,
                warnings: Vec::new(),
                needs_git_check: false,
            });
        }
        if name == ".build" && pm & M_PACKAGE_SWIFT != 0 {
            return Some(Artifact {
                node: i,
                kind: ".build".to_string(),
                restore: Some("swift build".to_string()),
                strong: true,
                warnings: Vec::new(),
                needs_git_check: false,
            });
        }
        if name == ".gradle" && pm & M_GRADLE != 0 {
            return Some(Artifact {
                node: i,
                kind: ".gradle".to_string(),
                restore: Some("./gradlew build".to_string()),
                strong: true,
                warnings: Vec::new(),
                needs_git_check: false,
            });
        }
        if name == ".dart_tool" && pm & M_PUBSPEC != 0 {
            return Some(Artifact {
                node: i,
                kind: ".dart_tool".to_string(),
                restore: Some("flutter pub get".to_string()),
                strong: true,
                warnings: Vec::new(),
                needs_git_check: false,
            });
        }
        if Self::GENERIC_OUTPUTS.contains(&name)
            && pm & (M_PACKAGE_JSON | M_CMAKE | M_SETUP_PY | M_PYPROJECT | M_GRADLE) != 0
            && tree.node(owner.node).markers() & M_GIT != 0
        {
            // Only with ecosystem evidence, and only if git ignores it and tracks nothing in it.
            if Self::subtree_has_media(tree, i) {
                return None;
            }
            let restore = if pm & M_PACKAGE_JSON != 0 {
                Some("npm run build".to_string())
            } else {
                None
            };
            return Some(Artifact {
                node: i,
                kind: name.to_string(),
                restore,
                strong: false,
                warnings: Vec::new(),
                needs_git_check: true,
            });
        }
        None
    }

    fn subtree_has_media(tree: &ScanTree, i: NodeID) -> bool {
        let mut found = false;
        tree.walk(i, |j| {
            let n = tree.node(j);
            if n.vid_bytes() > 0 || n.aud_bytes() > 10_000_000 {
                found = true;
            }
            !found
        });
        found
    }

    /// Runs git checks across a bounded worker pool to avoid thread/FD spikes on large repos.
    fn git_statuses(checks: &[(NodeID, String, String)]) -> BTreeMap<NodeID, GitStatus> {
        let mut out: BTreeMap<NodeID, GitStatus> = BTreeMap::new();
        if checks.is_empty() {
            return out;
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let n_workers = checks.len().min(crate::sys::default_threads().min(8));
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..n_workers)
                .map(|_| {
                    s.spawn(|| {
                        let mut mine = Vec::new();
                        loop {
                            let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            if idx >= checks.len() {
                                break;
                            }
                            let c = &checks[idx];
                            let ignored = shell::run_full(
                                &[
                                    "git".into(),
                                    "-C".into(),
                                    c.2.clone(),
                                    "check-ignore".into(),
                                    "-q".into(),
                                    c.1.clone(),
                                ],
                                Some(&c.2),
                                10.0,
                                &[],
                                &|| false,
                            )
                            .ok();
                            let tracked = shell::run_full(
                                &[
                                    "git".into(),
                                    "-C".into(),
                                    c.2.clone(),
                                    "ls-files".into(),
                                    "--".into(),
                                    c.1.clone(),
                                ],
                                Some(&c.2),
                                20.0,
                                &[],
                                &|| false,
                            )
                            .stdout
                            .chars()
                            .any(|ch| !ch.is_whitespace());
                            mine.push((c.0, GitStatus { ignored, tracked }));
                        }
                        mine
                    })
                })
                .collect();
            for h in handles {
                if let Ok(items) = h.join() {
                    out.extend(items);
                }
            }
        });
        out
    }

    fn git_checked(a: &Artifact, g: GitStatus) -> Artifact {
        let mut a = a.clone();
        if g.ignored && !g.tracked {
            a.strong = true;
        } else {
            a.strong = false;
            a.warnings.push(if g.tracked {
                l(
                    "里面有 git 跟踪的文件，不会删",
                    "contains git-tracked files",
                )
            } else {
                l(
                    "没有被 git 忽略，可能不是构建产物",
                    "not ignored by git: may not be a build output",
                )
            });
        }
        a
    }

    fn reason(kind: &str) -> String {
        match kind {
            "node_modules" => l(
                "npm 依赖，可以按锁文件重新安装",
                "npm dependencies, reinstallable from the lockfile",
            ),
            "venv" => l(
                "Python 虚拟环境，可以重建",
                "Python virtualenv, can be recreated",
            ),
            "target" => l(
                "Rust/Java 编译产物，重新编译即可",
                "Rust/Java build output, rebuilt by compiling",
            ),
            ".build" => l("SwiftPM 编译产物", "SwiftPM build output"),
            ".gradle" => l("Gradle 缓存", "Gradle cache"),
            ".dart_tool" => l("Dart/Flutter 工具缓存", "Dart/Flutter tool cache"),
            kind if Self::JS_BUILD_CACHES.contains(&kind) => {
                l("前端构建缓存", "front-end build cache")
            }
            _ => l("构建输出，被 git 忽略", "build output ignored by git"),
        }
    }
}

/// Scratch folders and small databases for the recognizer tests.
#[cfg(test)]
pub(crate) mod fx {
    use std::path::Path;
    use std::time::{Duration, SystemTime};

    use super::ScanTree;
    use crate::fastscan::ScanOptions;

    /// A scratch folder on the data volume (APFS, so clones work). Removed when dropped.
    pub(crate) struct Fixture {
        pub root: String,
        base: String,
    }

    impl Fixture {
        pub(crate) fn new(name: &str) -> Fixture {
            static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let nanos = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.subsec_nanos());
            let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let id = format!("{:08x}", nanos ^ seq.rotate_left(16));
            let mut tmp = std::env::temp_dir().to_string_lossy().into_owned();
            if !tmp.ends_with('/') {
                tmp.push('/');
            }
            let base = format!("{tmp}smd-tests/{id}");
            let root = format!(
                "{base}/{}",
                name.chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect::<String>()
            );
            std::fs::create_dir_all(&root).expect("fixture folder");
            Fixture { root, base }
        }

        pub(crate) fn path(&self, rel: &str) -> String {
            format!("{}/{}", self.root, rel)
        }

        /// A file of `mb` megabytes whose blocks are really allocated, or one holding `text`.
        pub(crate) fn file(&self, rel: &str, mb: usize, text: Option<&str>) -> String {
            let p = self.path(rel);
            std::fs::create_dir_all(Path::new(&p).parent().expect("parent")).expect("folder");
            if let Some(text) = text {
                std::fs::write(&p, text).expect("write");
            } else {
                let len = mb.max(1) << 20;
                let mut bytes = vec![0u8; len];
                // Zeros may live nowhere on APFS: a non-zero byte in every page keeps the size honest.
                let mut x = 0x2545_F491_4F6C_DD1Du64 ^ len as u64;
                for b in bytes.iter_mut().step_by(4096) {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    *b = (x % 255 + 1) as u8;
                }
                std::fs::write(&p, bytes).expect("write");
            }
            p
        }

        /// Makes everything look untouched for `days`.
        pub(crate) fn age(&self, days: i64) {
            let date = SystemTime::now() - Duration::from_secs((days as u64) * 86400);
            let mut all = vec![self.root.clone()];
            let mut i = 0;
            while i < all.len() {
                if let Ok(entries) = std::fs::read_dir(&all[i]) {
                    for e in entries.flatten() {
                        all.push(e.path().to_string_lossy().into_owned());
                    }
                }
                i += 1;
            }
            // Children first, so setting one doesn't count as a change to its parent.
            for p in all.iter().rev() {
                if let Ok(f) = std::fs::File::open(p) {
                    let _ = f.set_modified(date);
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
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::insights::ActivityIndex;

    fn context<'a>(
        tree: &'a ScanTree,
        activity: &'a ActivityIndex,
        sleep: i64,
    ) -> RecognizeContext<'a> {
        let mut c = RecognizeContext::new(tree, activity, fmt::now(), sleep, paths::home_dir());
        c.allow_any_path = true;
        c
    }

    #[test]
    fn project_artifacts_and_restore_commands() {
        let f = fx::Fixture::new("projectArtifactsAndRestoreCommands");
        f.file("proj/.git/HEAD", 0, Some("ref"));
        f.file("proj/package.json", 0, Some("{}"));
        f.file("proj/pnpm-lock.yaml", 0, Some("lock"));
        f.file("proj/node_modules/x/big.bin", 30, None);
        f.file("proj/py/pyproject.toml", 0, Some("[project]"));
        f.file("proj/py/uv.lock", 0, Some("lock"));
        f.file("proj/py/.venv/pyvenv.cfg", 0, Some("home = /usr/bin"));
        f.file("proj/py/.venv/lib/site.bin", 30, None);
        f.file("proj/rs/Cargo.toml", 0, Some("[package]"));
        f.file(
            "proj/rs/target/CACHEDIR.TAG",
            0,
            Some("Signature: 8a477f597d28d172789f06886806bc55"),
        );
        f.file("proj/rs/target/debug/app", 30, None);
        f.file("proj/other/target/data.bin", 30, None); // not a Rust project: keep
        f.age(120);
        let activity = ActivityIndex::new();
        let (things, venvs) = ProjectRecognizer::recognize(&context(&f.scan(), &activity, 30));
        let p = things.first().expect("a project");
        let by_kind: BTreeMap<&str, &ReclaimItem> =
            p.items.iter().map(|i| (i.label.as_str(), i)).collect();
        assert_eq!(
            by_kind["node_modules"].restore.as_deref(),
            Some("pnpm install")
        );
        assert_eq!(by_kind["venv"].restore.as_deref(), Some("uv sync"));
        assert_eq!(by_kind["target"].restore.as_deref(), Some("cargo build"));
        assert_eq!(p.items.iter().filter(|i| i.label == "target").count(), 1);
        assert!(p.items.iter().all(|i| i.preselected));
        assert_eq!(venvs.len(), 1);
    }

    #[test]
    fn active_projects_are_not_preselected() {
        let f = fx::Fixture::new("activeProjectsAreNotPreselected");
        f.file("proj/.git/HEAD", 0, Some("ref"));
        f.file("proj/package.json", 0, Some("{}"));
        f.file("proj/package-lock.json", 0, Some("{}"));
        f.file("proj/node_modules/x/big.bin", 30, None);
        let activity = ActivityIndex::new();
        let (things, _) = ProjectRecognizer::recognize(&context(&f.scan(), &activity, 30));
        let any_pre = things
            .first()
            .is_some_and(|t| t.items.iter().any(|i| i.preselected));
        assert!(!any_pre);
    }

    /// An external disk: projects anywhere on it, but not in its top-level dot folders
    /// (.vscode-server moved off the home folder is full of package.json + node_modules).
    #[test]
    fn external_disk_projects() {
        let f = fx::Fixture::new("externalDiskProjects");
        f.file("package.json", 0, Some("{}")); // the disk itself is not a project
        f.file("work/proj/.git/HEAD", 0, Some("ref"));
        f.file("work/proj/package.json", 0, Some("{}"));
        f.file("work/proj/package-lock.json", 0, Some("{}"));
        f.file("work/proj/node_modules/x/big.bin", 30, None);
        f.file(".vscode-server/extensions/ext/package.json", 0, Some("{}"));
        f.file(
            ".vscode-server/extensions/ext/package-lock.json",
            0,
            Some("{}"),
        );
        f.file(
            ".vscode-server/extensions/ext/node_modules/y/big.bin",
            30,
            None,
        );
        f.file("Offload/bun/install/global/package.json", 0, Some("{}"));
        f.file("Offload/bun/install/global/bun.lock", 0, Some("{}"));
        f.file(
            "Offload/bun/install/global/node_modules/z/big.bin",
            30,
            None,
        );
        f.age(120);
        let tree = f.scan();
        let activity = ActivityIndex::new();
        let mut ctx = context(&tree, &activity, 30);
        // As on an external disk: the disk's top-level hidden folders are left out.
        if let Some(root) = tree.find(&f.root) {
            ctx.off_limits = tree
                .children(root)
                .into_iter()
                .filter(|&c| tree.name(c).starts_with('.'))
                .map(|c| tree.path(c))
                .collect();
        }
        let (projects, _) = ProjectRecognizer::recognize(&ctx);
        assert_eq!(
            projects.iter().map(|t| t.path.clone()).collect::<Vec<_>>(),
            vec![Some(f.path("work/proj"))]
        );
        assert!(projects[0].items[0].preselected);
    }
}
