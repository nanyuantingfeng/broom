use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use disk_core::firmlinks;
use disk_core::fmt::{self, Timestamp, l};
use disk_core::guards;
use disk_core::model::{ReclaimAction, ReclaimItem, Report, Thing, ThingKind, Tier};
use disk_core::paths;
use disk_core::report_store::{DayPoint, ThingPoint};
use disk_core::store::Store;
use disk_core::tree::ScanTree;
use disk_core::volume::{ExternalVolume, VolumeInfo};

/// `--demo`: made-up projects, renders, caches and models, for screenshots and for
/// trying the app. Nothing is read from or written to the disk, and Clean Up only
/// pretends. Paths sit under the real home folder so they show as `~/…`.
#[derive(Clone, Debug)]
pub struct DemoData {
    pub report: Report,
    pub tree: Option<Arc<ScanTree>>,
    pub history: Vec<DayPoint>,
    /// The same days thing by thing, for the timeline's breakdown.
    pub thing_history: Vec<ThingPoint>,
    pub volume: VolumeInfo,
    pub user_files: u64,
    pub applications: u64,
    /// A made-up external disk.
    pub external: ExternalDemo,
}

/// What [`DemoData::external_disk`] returns: the disk, its report and its index.
#[derive(Clone, Debug)]
pub struct ExternalDemo {
    pub volume: ExternalVolume,
    pub report: Report,
    pub tree: Option<Arc<ScanTree>>,
}

impl DemoData {
    pub fn make(now: Timestamp) -> DemoData {
        let mut b = Builder::new(now);
        b.projects();
        b.media();
        b.dev_caches();
        b.models();
        b.apps();
        b.app_data();
        b.large_files();
        b.browsers();

        let mut volume = VolumeInfo::of(firmlinks::DATA_ROOT);
        volume.uuid = "demo".into();
        volume.total = 994_662_584_320;
        volume.free = gb(61.4);
        volume.important_free = volume.free + gb(12.8);
        let other_volumes = gb(30.9);
        volume.data_used = volume.used() - other_volumes;
        let hidden = gb(17.6);
        b.system(&volume, hidden, other_volumes);

        let history = b.history(volume.free);
        let tree = b.tree();
        let report = Report::new(
            now - 4.0 * 60.0,
            volume.total,
            volume.free,
            volume.data_used - hidden,
            b.things,
        );
        DemoData {
            report,
            tree,
            history: history.0,
            thing_history: history.1,
            volume,
            user_files: gb(262.0),
            applications: gb(62.0),
            external: DemoData::external_disk(now),
        }
    }

    /// "Studio SSD": old client projects and a film's render frames among footage and photos.
    pub fn external_disk(now: Timestamp) -> ExternalDemo {
        let root = "/Volumes/Studio SSD";
        let v = ExternalVolume {
            name: "Studio SSD".into(),
            path: root.into(),
            uuid: "demo-studio-ssd".into(),
            total: 2_000_189_177_856,
            free: gb(612.0),
        };
        let ago = |days: f64| now - days * 86400.0;
        let art =
            |path: String, kind: &str, size: f64, restore: &str, pre: bool, reason: String| {
                ReclaimItem::new(
                    format!("art:{path}"),
                    kind,
                    Some(path.clone()),
                    gb(size),
                    None,
                    Tier::Regenerable,
                    ReclaimAction::Delete { path },
                    Some(restore.to_string()),
                    reason,
                    pre,
                )
            };
        let npm = l(
            "npm 依赖，可以按锁文件重新安装",
            "npm dependencies, reinstallable from the lockfile",
        );
        let rust = l(
            "Rust/Java 编译产物，重新编译即可",
            "Rust/Java build output, rebuilt by compiling",
        );
        let py = l(
            "Python 虚拟环境，可以重建",
            "Python virtualenv, can be recreated",
        );
        let p = format!("{root}/Projects/");
        let film = format!("{root}/Films/harbor-documentary");
        let client = format!("{p}client-portal-2024");
        let mut things = vec![
            Thing {
                last_active: Some(ago(412.0)),
                activity_source: Some(l("文件改动", "file changes")),
                detail: Some(l("沉睡 412 天", "asleep for 412 days")),
                items: vec![
                    art(
                        format!("{client}/node_modules"),
                        "node_modules",
                        4.1,
                        "npm ci",
                        true,
                        npm,
                    ),
                    art(
                        format!("{client}/dist"),
                        "dist",
                        0.9,
                        "npm run build",
                        true,
                        l("构建输出，被 git 忽略", "build output ignored by git"),
                    ),
                ],
                ..Thing::new(
                    format!("project:{client}"),
                    ThingKind::Project,
                    "client-portal-2024",
                    Some(client),
                    gb(6.8),
                )
            },
            Thing {
                last_active: Some(ago(198.0)),
                activity_source: Some("Claude Code".into()),
                detail: Some(l("沉睡 198 天", "asleep for 198 days")),
                items: vec![art(
                    format!("{p}tile-engine/target"),
                    "target",
                    12.6,
                    "cargo build",
                    true,
                    rust,
                )],
                ..Thing::new(
                    format!("project:{p}tile-engine"),
                    ThingKind::Project,
                    "tile-engine",
                    Some(format!("{p}tile-engine")),
                    gb(14.2),
                )
            },
            Thing {
                last_active: Some(ago(12.0)),
                activity_source: Some("Codex".into()),
                items: vec![art(
                    format!("{p}speech-dataset-tools/.venv"),
                    "venv",
                    4.4,
                    "uv sync",
                    false,
                    py,
                )],
                ..Thing::new(
                    format!("project:{p}speech-dataset-tools"),
                    ThingKind::Project,
                    "speech-dataset-tools",
                    Some(format!("{p}speech-dataset-tools")),
                    gb(5.3),
                )
            },
        ];
        things.push(Thing {
            detail: Some(l("1 组帧序列", "1 frame folders")),
            items: vec![ReclaimItem::new(
                format!("frames:{film}/render/frames"),
                l("渲染帧 14400 张", "14,400 rendered frames"),
                Some(format!("{film}/render/frames")),
                gb(48.6),
                None,
                Tier::Regenerable,
                ReclaimAction::Delete { path: format!("{film}/render/frames") },
                Some(l("用原工程重新渲染", "re-render from the source project")),
                l(
                    &format!("成片已存在：{film}/harbor-final.mov（帧数与时长 × 帧率吻合）"),
                    &format!("final video exists: {film}/harbor-final.mov (frame count matches duration × fps)"),
                ),
                true,
            )],
            ..Thing::new(
                format!("media:{film}"),
                ThingKind::Media,
                l("渲染中间帧 · harbor-documentary", "Render frames · harbor-documentary"),
                Some(film),
                gb(48.6),
            )
        });
        let mut folders: HashMap<String, u64> = [
            (format!("{root}/Footage"), gb(742.0)),
            (format!("{root}/Photos"), gb(318.0)),
            (format!("{root}/Backups"), gb(166.0)),
            (format!("{root}/Films"), gb(61.0)),
            (format!("{root}/Projects"), gb(3.0)),
        ]
        .into();
        let mut folded: BTreeSet<String> = BTreeSet::new();
        for t in &things {
            let mut rest = t.bytes;
            for i in &t.items {
                let Some(ip) = &i.path else { continue };
                *folders.entry(ip.clone()).or_insert(0) += i.bytes;
                rest = rest.saturating_sub(i.bytes);
                if ["node_modules", "venv", "target"].contains(&i.label.as_str()) {
                    folded.insert(ip.clone());
                }
            }
            if let Some(tp) = &t.path {
                *folders.entry(tp.clone()).or_insert(0) += rest;
            }
        }
        let tree = ScanTree::synthetic(root, &folders, &folded, ago(3.0));
        let report = Report::new(now - 20.0 * 60.0, v.total, v.free, v.used(), things);
        ExternalDemo {
            volume: v,
            report,
            tree: tree.map(Arc::new),
        }
    }
}

fn gb(x: f64) -> u64 {
    (x * 1e9) as u64
}

/// `.command(argv:cwd: nil)`.
fn command(argv: &[&str]) -> ReclaimAction {
    ReclaimAction::Command {
        argv: argv.iter().copied().map(String::from).collect(),
        cwd: None,
    }
}

struct Builder {
    now: Timestamp,
    h: String,
    things: Vec<Thing>,
    /// The apps' folders in ~/Library and their sizes, for the index.
    app_folders: HashMap<String, u64>,
}

/// The arguments of [`Builder::app`].
struct MadeUpApp<'a> {
    name: &'a str,
    file: &'a str,
    size: f64,
    days: Option<f64>,
    data: &'a [(&'a str, f64)],
    caches: &'a [(&'a str, f64)],
    app_store: bool,
    warnings: Vec<String>,
}

/// The arguments of [`Builder::profile`].
struct Profile<'a> {
    title: &'a str,
    dir: &'a str,
    app: Option<&'a str>,
    days: f64,
    cache: f64,
    history: i64,
    downloads: i64,
    cookies: i64,
    forms: i64,
    sessions: bool,
    firefox: bool,
    gone: bool,
}

impl Builder {
    fn new(now: Timestamp) -> Builder {
        Builder {
            now,
            h: paths::home_dir(),
            things: Vec::new(),
            app_folders: HashMap::new(),
        }
    }

    fn ago(&self, days: f64) -> Timestamp {
        self.now - days * 86400.0
    }

    // MARK: projects

    #[allow(clippy::too_many_arguments)]
    fn artifact(
        &self,
        path: String,
        kind: &str,
        size: f64,
        estimate: Option<f64>,
        restore: Option<&str>,
        pre: bool,
        warnings: Vec<String>,
    ) -> ReclaimItem {
        let reason = match kind {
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
            ".next" => l("前端构建缓存", "front-end build cache"),
            _ => l("构建输出，被 git 忽略", "build output ignored by git"),
        };
        let mut item = ReclaimItem::new(
            format!("art:{path}"),
            kind,
            Some(path.clone()),
            gb(size),
            estimate.map(gb),
            Tier::Regenerable,
            ReclaimAction::Delete { path },
            restore.map(str::to_string),
            reason,
            pre,
        );
        item.warnings = warnings;
        item
    }

    fn shared(&self, size: f64) -> String {
        l(
            &format!(
                "其中 {} 和别处共享（克隆或硬链接），单删这一项腾不出来",
                fmt::bytes(gb(size))
            ),
            &format!(
                "{} is shared with other places and stays allocated",
                fmt::bytes(gb(size))
            ),
        )
    }

    fn recent(&self) -> String {
        let d = fmt::stamp(fmt::now() - 2.0 * 86400.0 - 3.0 * 3600.0, fmt::now());
        l(
            &format!("{d} 还有改动，所以没预选"),
            &format!("changed {d}, so not preselected"),
        )
    }

    fn project(&mut self, name: &str, size: f64, days: i64, source: &str, items: Vec<ReclaimItem>) {
        let path = format!("{}/workspace/{name}", self.h);
        self.things.push(Thing {
            last_active: Some(self.ago(days as f64 + 0.3)),
            activity_source: Some(source.to_string()),
            detail: (days >= 30).then(|| {
                l(
                    &format!("沉睡 {days} 天"),
                    &format!("asleep for {days} days"),
                )
            }),
            items,
            ..Thing::new(
                format!("project:{path}"),
                ThingKind::Project,
                name,
                Some(path),
                gb(size),
            )
        });
    }

    fn projects(&mut self) {
        let w = format!("{}/workspace/", self.h);
        let files = l("文件改动", "file changes");
        self.project(
            "pixel-forge",
            22.9,
            74,
            "Claude Code",
            vec![
                self.artifact(
                    format!("{w}pixel-forge/target"),
                    "target",
                    18.4,
                    None,
                    Some("cargo build"),
                    true,
                    Vec::new(),
                ),
                self.artifact(
                    format!("{w}pixel-forge/web/node_modules"),
                    "node_modules",
                    1.3,
                    None,
                    Some("pnpm install"),
                    true,
                    Vec::new(),
                ),
                self.artifact(
                    format!("{w}pixel-forge/web/.next"),
                    ".next",
                    0.62,
                    None,
                    Some("npm run build"),
                    true,
                    Vec::new(),
                ),
            ],
        );
        self.project(
            "voice-clone-lab",
            8.1,
            46,
            "Codex",
            vec![
                self.artifact(
                    format!("{w}voice-clone-lab/.venv"),
                    "venv",
                    7.2,
                    Some(1.9),
                    Some("uv sync"),
                    true,
                    vec![self.shared(5.3)],
                ),
                ReclaimItem::new(
                    format!("pycache:{w}voice-clone-lab"),
                    l("Python 缓存 ×23", "Python caches ×23"),
                    None,
                    gb(0.21),
                    None,
                    Tier::Regenerable,
                    ReclaimAction::DeleteAll { paths: Vec::new() },
                    None,
                    l("运行时自动重建", "rebuilt automatically when code runs"),
                    true,
                ),
            ],
        );
        self.project(
            "rag-notes",
            3.6,
            58,
            "Claude Code",
            vec![self.artifact(
                format!("{w}rag-notes/.venv"),
                "venv",
                3.1,
                Some(0.4),
                Some("uv sync"),
                true,
                vec![self.shared(2.7)],
            )],
        );
        self.project(
            "storyboard-ai",
            4.6,
            2,
            "Claude Code",
            vec![
                self.artifact(
                    format!("{w}storyboard-ai/node_modules"),
                    "node_modules",
                    2.3,
                    None,
                    Some("pnpm install"),
                    false,
                    vec![self.recent()],
                ),
                self.artifact(
                    format!("{w}storyboard-ai/.next"),
                    ".next",
                    1.1,
                    None,
                    Some("npm run build"),
                    false,
                    vec![self.recent()],
                ),
            ],
        );
        self.project(
            "comfy-workflows",
            5.1,
            9,
            "Claude Code",
            vec![self.artifact(
                format!("{w}comfy-workflows/.venv"),
                "venv",
                4.6,
                None,
                Some("uv sync"),
                false,
                Vec::new(),
            )],
        );
        self.project(
            "habit-tracker-ios",
            4.0,
            133,
            &files,
            vec![self.artifact(
                format!("{w}habit-tracker-ios/.build"),
                ".build",
                3.4,
                None,
                Some("swift build"),
                true,
                Vec::new(),
            )],
        );
        self.project(
            "agent-playground",
            2.0,
            0,
            "Claude Code",
            vec![self.artifact(
                format!("{w}agent-playground/node_modules"),
                "node_modules",
                1.6,
                None,
                Some("bun install"),
                false,
                vec![self.recent()],
            )],
        );
        self.project(
            "landing-page-2025",
            1.3,
            210,
            "shell",
            vec![
                self.artifact(
                    format!("{w}landing-page-2025/node_modules"),
                    "node_modules",
                    0.98,
                    None,
                    Some("npm install"),
                    false,
                    vec![l(
                        "没有锁文件，重装后的版本可能不同",
                        "no lockfile: reinstall may resolve different versions",
                    )],
                ),
                self.artifact(
                    format!("{w}landing-page-2025/dist"),
                    "dist",
                    0.12,
                    None,
                    Some("npm run build"),
                    true,
                    Vec::new(),
                ),
            ],
        );
    }

    // MARK: media

    fn frames(
        &self,
        path: String,
        count: i64,
        size: f64,
        video: String,
        pre: bool,
        warnings: Vec<String>,
    ) -> ReclaimItem {
        ReclaimItem {
            warnings,
            ..ReclaimItem::new(
                format!("frames:{path}"),
                l(
                    &format!("渲染帧 {count} 张"),
                    &format!("{count} rendered frames"),
                ),
                Some(path.clone()),
                gb(size),
                None,
                Tier::Regenerable,
                ReclaimAction::Delete { path },
                Some(l("用原工程重新渲染", "re-render from the source project")),
                l(
                    &format!(
                        "成片已存在：{}（帧数与时长 × 帧率吻合）",
                        fmt::tilde(&video)
                    ),
                    &format!(
                        "final video exists: {} (frame count matches duration × fps)",
                        fmt::tilde(&video)
                    ),
                ),
                pre,
            )
        }
    }

    fn media(&mut self) {
        let promo = format!("{}/Movies/promo-video", self.h);
        let stills = format!("{promo}/stills");
        self.things.push(Thing {
            detail: Some(l("2 组帧序列", "2 frame folders")),
            items: vec![
                self.frames(
                    format!("{promo}/frames"),
                    7304,
                    21.6,
                    format!("{promo}/promo-final.mp4"),
                    true,
                    Vec::new(),
                ),
                ReclaimItem::new(
                    format!("frames:{stills}"),
                    l("图片序列 1800 张", "1800-image sequence"),
                    Some(stills.clone()),
                    gb(3.1),
                    None,
                    Tier::Yours,
                    ReclaimAction::Trash { path: stills },
                    None,
                    l(
                        "像渲染帧，但没找到对应的成片，按你的文件处理",
                        "looks like frames, but no matching final video was found",
                    ),
                    false,
                ),
            ],
            ..Thing::new(
                format!("media:{promo}"),
                ThingKind::Media,
                l("渲染中间帧 · promo-video", "Render frames · promo-video"),
                Some(promo),
                gb(24.7),
            )
        });
        let ep = format!("{}/workspace/explainer-ep3", self.h);
        let d = fmt::stamp(fmt::now() - 86400.0 - 5.0 * 3600.0, fmt::now());
        self.things.push(Thing {
            detail: Some(l("1 组帧序列", "1 frame folders")),
            items: vec![self.frames(
                format!("{ep}/out/frames"),
                2910,
                8.2,
                format!("{ep}/out/explainer-ep3.mp4"),
                false,
                vec![l(
                    &format!("{d} 刚渲染过，所以没预选"),
                    &format!("rendered {d}, so not preselected"),
                )],
            )],
            ..Thing::new(
                format!("media:{ep}"),
                ThingKind::Media,
                l(
                    "渲染中间帧 · explainer-ep3",
                    "Render frames · explainer-ep3",
                ),
                Some(ep),
                gb(8.2),
            )
        });
    }

    // MARK: dev caches

    #[allow(clippy::too_many_arguments)]
    fn cache(
        &mut self,
        id: &str,
        title: &str,
        path: &str,
        size: f64,
        action: ReclaimAction,
        reason: String,
        pre: bool,
    ) {
        let item = ReclaimItem::new(
            format!("cache:{id}"),
            title,
            Some(path.to_string()),
            gb(size),
            None,
            Tier::Regenerable,
            action,
            None,
            reason,
            pre,
        );
        self.things.push(Thing {
            items: vec![item],
            ..Thing::new(
                format!("cache:{id}"),
                ThingKind::DevCache,
                title,
                Some(path.to_string()),
                gb(size),
            )
        });
    }

    fn dev_caches(&mut self) {
        let uv = format!("{}/.cache/uv", self.h);
        let venvs = [
            format!("{}/workspace/voice-clone-lab/.venv", self.h),
            format!("{}/workspace/rag-notes/.venv", self.h),
        ];
        let mut prune = ReclaimItem::new(
            "uv:prune",
            "uv cache prune",
            Some(uv.clone()),
            gb(31.5),
            Some(gb(4.8)),
            Tier::Regenerable,
            command(&["uv", "cache", "prune"]),
            None,
            l(
                "删除旧版本格式的缓存和没人引用的条目",
                "drops old-format buckets and unreferenced entries",
            ),
            false,
        );
        prune.estimate_is_lower_bound = true;
        let mut clean = ReclaimItem::new(
            "uv:clean",
            "uv cache clean",
            Some(uv.clone()),
            gb(31.5),
            Some(gb(9.6)),
            Tier::Regenerable,
            command(&["uv", "cache", "clean"]),
            None,
            l(
                "清空整个 uv 缓存，以后装包会重新下载",
                "empties the whole uv cache; packages are re-downloaded later",
            ),
            false,
        );
        clean.warnings = vec![l(
            "其中 14.2 GB 被现有 .venv 克隆引用，单清缓存腾不出来",
            "14.2 GB is cloned into existing venvs and stays until they go too",
        )];
        clean.covers = vec!["uv:prune".into()];
        let mut actions: Vec<ReclaimAction> = vec![command(&["uv", "cache", "clean"])];
        actions.extend(
            venvs
                .iter()
                .cloned()
                .map(|path| ReclaimAction::Delete { path }),
        );
        let mut combo = ReclaimItem::new(
            "uv:combo",
            l(
                "uv cache clean + 2 个沉睡项目的 .venv",
                "uv cache clean + 2 sleeping-project venvs",
            ),
            Some(uv.clone()),
            gb(41.8),
            Some(gb(26.4)),
            Tier::Regenerable,
            ReclaimAction::Compound { actions },
            Some(l("在各项目里运行 uv sync", "run uv sync in each project")),
            l(
                "缓存和沉睡项目的环境一起清，克隆共享的数据才会真正释放",
                "clearing the cache together with sleeping venvs frees the cloned data too",
            ),
            true,
        );
        combo.warnings = vec![l(
            "仍有 3.1 GB 被活跃项目的 .venv 引用",
            "3.1 GB stays referenced by active venvs",
        )];
        combo.covers = vec!["uv:prune".into(), "uv:clean".into()];
        combo
            .covers
            .extend(venvs.iter().map(|v| format!("art:{v}")));
        self.things.push(Thing {
            detail: Some(l(
                "单清缓存实际腾出 9.6 GB；14.2 GB 与 .venv 共享",
                "clearing alone frees 9.6 GB; 14.2 GB is shared with venvs",
            )),
            items: vec![prune, clean, combo],
            ..Thing::new(
                "cache:uv",
                ThingKind::DevCache,
                "uv cache",
                Some(uv),
                gb(31.5),
            )
        });

        let store = format!("{}/Library/pnpm/store", self.h);
        let mut pnpm = ReclaimItem::new(
            "cache:pnpm",
            "pnpm store prune",
            Some(store.clone()),
            gb(12.3),
            Some(gb(3.2)),
            Tier::Regenerable,
            command(&["pnpm", "store", "prune"]),
            None,
            l(
                "只删除没有项目在用的包",
                "removes only packages no project references",
            ),
            true,
        );
        pnpm.estimate_is_lower_bound = true;
        self.things.push(Thing {
            items: vec![pnpm],
            ..Thing::new(
                "cache:pnpm",
                ThingKind::DevCache,
                "pnpm store",
                Some(store),
                gb(12.3),
            )
        });

        self.cache(
            "npm",
            "npm cache",
            &format!("{}/.npm/_cacache", self.h),
            4.1,
            command(&["npm", "cache", "clean", "--force"]),
            l(
                "npm 下载缓存，需要时会重新下载",
                "npm download cache, re-downloaded on demand",
            ),
            true,
        );
        self.cache(
            "brew",
            "Homebrew cache",
            &format!("{}/Library/Caches/Homebrew", self.h),
            2.7,
            command(&["brew", "cleanup", "--prune=all", "-s"]),
            l("Homebrew 下载过的安装包", "downloaded Homebrew bottles"),
            true,
        );
        self.cache(
            "cargo-registry",
            "Cargo registry",
            &format!("{}/.cargo/registry", self.h),
            1.9,
            ReclaimAction::Delete {
                path: format!("{}/.cargo/registry", self.h),
            },
            l(
                "crate 源码和压缩包，编译时会重新下载",
                "crate sources, re-downloaded when building",
            ),
            false,
        );
        self.cache(
            "puppeteer",
            "Puppeteer browsers",
            &format!("{}/.cache/puppeteer", self.h),
            1.1,
            ReclaimAction::Delete {
                path: format!("{}/.cache/puppeteer", self.h),
            },
            l(
                "Puppeteer 下载的浏览器，需要时会重新下载",
                "browsers downloaded by Puppeteer",
            ),
            false,
        );

        let dd = format!("{}/Library/Developer/Xcode/DerivedData", self.h);
        let derived = |name: &str, folder: &str, size: f64, gone: bool, days: f64| {
            let path = format!("{dd}/{folder}");
            let used = fmt::ago(Some(self.ago(days)), fmt::now());
            ReclaimItem::new(
                format!("dd:{path}"),
                name,
                Some(path.clone()),
                gb(size),
                None,
                Tier::Regenerable,
                ReclaimAction::Delete { path },
                Some(l(
                    "Xcode 下次编译时重建",
                    "rebuilt by Xcode on the next build",
                )),
                if gone {
                    l("对应的工程已经不在了", "its project no longer exists")
                } else {
                    l(
                        &format!("Xcode 编译缓存，{used}用过"),
                        &format!("Xcode build cache, last used {used}"),
                    )
                },
                gone || days >= 30.0,
            )
        };
        self.things.push(Thing {
            items: vec![
                derived(
                    "HabitTracker.xcodeproj",
                    "HabitTracker-bxkqhzdjmfplowaeodfvqurlcpcz",
                    6.2,
                    true,
                    140.0,
                ),
                derived(
                    "Weather.xcworkspace",
                    "Weather-gzhcwqbyxlnfdmaoeksjtiuvrpqa",
                    5.3,
                    false,
                    3.0,
                ),
                derived(
                    "PixelForgeMac.xcodeproj",
                    "PixelForgeMac-dqfmlwzhxkcnbtaoyerpsujgvivh",
                    3.1,
                    false,
                    65.0,
                ),
            ],
            ..Thing::new(
                "cache:deriveddata",
                ThingKind::DevCache,
                "Xcode DerivedData",
                Some(dd),
                gb(14.6),
            )
        });

        let devices = format!("{}/Library/Developer/CoreSimulator/Devices", self.h);
        self.things.push(Thing {
            items: vec![
                ReclaimItem::new(
                    "sim:unavailable",
                    l("4 个不可用的模拟器", "4 unavailable simulators"),
                    None,
                    gb(8.9),
                    None,
                    Tier::Regenerable,
                    command(&["xcrun", "simctl", "delete", "unavailable"]),
                    None,
                    l(
                        "对应的系统版本已经不存在，无法再启动",
                        "their runtime is gone; they can't boot anymore",
                    ),
                    true,
                ),
                ReclaimItem::new(
                    "sim:stale",
                    l("3 个半年没启动的模拟器", "3 simulators unused for 6 months"),
                    None,
                    gb(11.2),
                    None,
                    Tier::Regenerable,
                    command(&["xcrun", "simctl", "delete", "demo-1", "demo-2", "demo-3"]),
                    Some(l("Xcode 里可随时重新创建", "recreate any time in Xcode")),
                    l(
                        "模拟器可以重建，但里面装的 App 和数据会丢",
                        "simulators can be recreated, but their apps and data are lost",
                    ),
                    false,
                ),
            ],
            ..Thing::new(
                "cache:simulators",
                ThingKind::DevCache,
                l("iOS 模拟器", "iOS Simulators"),
                Some(devices),
                gb(22.8),
            )
        });

        let note = l(
            "宿主机上的磁盘镜像会稍后才缩小，执行后实测",
            "the VM disk image on the Mac shrinks later; measured after running",
        );
        self.things.push(Thing {
            detail: Some(l(
                "不会运行 docker system prune：它会删掉停止的容器和本地构建的镜像",
                "never runs docker system prune: it deletes stopped containers and local images",
            )),
            items: vec![
                ReclaimItem {
                    warnings: vec![note.clone()],
                    ..ReclaimItem::new(
                        "docker:builder",
                        "docker builder prune",
                        None,
                        gb(7.4),
                        None,
                        Tier::Regenerable,
                        command(&["docker", "builder", "prune", "-f"]),
                        None,
                        l(
                            "镜像构建缓存，下次构建会重新生成",
                            "image build cache, rebuilt on the next build",
                        ),
                        true,
                    )
                },
                ReclaimItem {
                    warnings: vec![note],
                    ..ReclaimItem::new(
                        "docker:dangling",
                        l("悬空镜像", "dangling images"),
                        None,
                        gb(2.2),
                        None,
                        Tier::Regenerable,
                        command(&["docker", "image", "prune", "-f"]),
                        None,
                        l(
                            "没有标签、也没有容器在用的旧镜像层",
                            "untagged layers no container uses",
                        ),
                        true,
                    )
                },
            ],
            ..Thing::new(
                "cache:docker",
                ThingKind::DevCache,
                "Docker / OrbStack",
                None,
                gb(9.6),
            )
        });
    }

    // MARK: models

    fn ollama(&self, name: &str, size: f64, days: f64) -> ReclaimItem {
        let pulled = fmt::ago(Some(self.ago(days)), fmt::now());
        ReclaimItem::new(
            format!("ollama:{name}"),
            name,
            None,
            gb(size),
            None,
            Tier::Regenerable,
            command(&["ollama", "rm", name]),
            Some(format!("ollama pull {name}")),
            l(
                &format!("下载于 {pulled}，可以重新 pull"),
                &format!("pulled {pulled}, can be pulled again"),
            ),
            false,
        )
    }

    fn hf(&self, hub: &str, repo: &str, size: f64, days: f64) -> ReclaimItem {
        let path = format!("{hub}/models--{}", repo.replace('/', "--"));
        let changed = fmt::ago(Some(self.ago(days)), fmt::now());
        ReclaimItem::new(
            format!("hf:{repo}"),
            repo,
            Some(path),
            gb(size),
            None,
            Tier::Regenerable,
            command(&["hf", "cache", "rm", repo, "-y"]),
            Some(l("用到时会重新下载", "re-downloaded when used")),
            l(
                &format!("最后改动 {changed}"),
                &format!("last changed {changed}"),
            ),
            false,
        )
    }

    fn models(&mut self) {
        let ol = format!("{}/.ollama/models", self.h);
        self.things.push(Thing {
            items: vec![
                self.ollama("qwen3:32b", 20.2, 95.0),
                self.ollama("gemma3:27b", 17.0, 150.0),
                self.ollama("nomic-embed-text:latest", 0.27, 240.0),
            ],
            ..Thing::new(
                "model:ollama",
                ThingKind::Model,
                "Ollama",
                Some(ol),
                gb(37.5),
            )
        });
        let hub = format!("{}/.cache/huggingface/hub", self.h);
        self.things.push(Thing {
            items: vec![
                self.hf(&hub, "black-forest-labs/FLUX.1-dev", 23.8, 120.0),
                self.hf(&hub, "openai/whisper-large-v3", 3.1, 64.0),
            ],
            ..Thing::new(
                "model:hf",
                ThingKind::Model,
                "Hugging Face",
                Some(hub),
                gb(27.0),
            )
        });
        let lms = format!("{}/.lmstudio/models", self.h);
        let qwen = format!("{lms}/lmstudio-community/Qwen3-14B-GGUF");
        self.things.push(Thing {
            items: vec![ReclaimItem::new(
                format!("lms:{qwen}"),
                "lmstudio-community/Qwen3-14B-GGUF",
                Some(qwen.clone()),
                gb(9.0),
                None,
                Tier::Yours,
                ReclaimAction::Trash { path: qwen },
                None,
                l("LM Studio 模型", "LM Studio model"),
                false,
            )],
            ..Thing::new(
                "model:lmstudio",
                ThingKind::Model,
                "LM Studio",
                Some(lms),
                gb(9.0),
            )
        });
    }

    // MARK: apps

    /// A made-up installed app: `data` are folders under ~/Library (GB), the ones in `caches` it
    /// rebuilds itself.
    fn app(&mut self, a: MadeUpApp<'_>) {
        let MadeUpApp {
            name,
            file,
            size,
            days,
            data,
            caches,
            app_store,
            warnings,
        } = a;
        let path = format!("/Applications/{file}");
        let lib = format!("{}/Library/", self.h);
        let data_bytes: u64 = data.iter().map(|d| gb(d.1)).sum();
        for (rel, g) in data {
            *self.app_folders.entry(format!("{lib}{rel}")).or_insert(0) += gb(*g);
        }
        // A cache inside a data folder is part of it, not extra.
        for (rel, g) in caches.iter().filter(|c| !data.iter().any(|d| d.0 == c.0)) {
            if let Some(outer) = data.iter().find(|d| rel.starts_with(&format!("{}/", d.0))) {
                let own = self
                    .app_folders
                    .entry(format!("{lib}{}", outer.0))
                    .or_insert(0);
                *own = own.saturating_sub(gb(*g));
            }
            *self.app_folders.entry(format!("{lib}{rel}")).or_insert(0) += gb(*g);
        }
        let restore = if app_store {
            l(
                "从 App Store 重新安装；数据可以从废纸篓放回",
                "reinstall from the App Store; put the data back from the Trash",
            )
        } else {
            l("从废纸篓放回", "put back from the Trash")
        };
        let reason = l(
            &format!(
                "应用 {}，连同资源库里 {} 处数据 {}，一起移到废纸篓",
                fmt::bytes(gb(size)),
                data.len(),
                fmt::bytes(data_bytes)
            ),
            &format!(
                "the app ({}) and its data in {} places in your Library ({}) go to the Trash",
                fmt::bytes(gb(size)),
                data.len(),
                fmt::bytes(data_bytes)
            ),
        );
        let mut actions: Vec<ReclaimAction> = vec![ReclaimAction::Trash { path: path.clone() }];
        actions.extend(data.iter().map(|d| ReclaimAction::Trash {
            path: format!("{lib}{}", d.0),
        }));
        let mut uninstall = ReclaimItem::new(
            format!("apps:uninstall:{path}"),
            l(&format!("卸载 {name}"), &format!("Uninstall {name}")),
            Some(path.clone()),
            gb(size) + data_bytes,
            None,
            Tier::Yours,
            ReclaimAction::Compound { actions },
            Some(restore),
            reason,
            false,
        );
        uninstall.warnings = warnings;
        uninstall.app = Some(path.clone());
        let mut items = vec![uninstall];
        if !caches.is_empty() {
            let c = ReclaimItem {
                app: Some(path.clone()),
                ..ReclaimItem::new(
                    format!("apps:caches:{path}"),
                    l(&format!("{name} 的缓存"), &format!("{name} caches")),
                    None,
                    caches.iter().map(|c| gb(c.1)).sum(),
                    None,
                    Tier::Regenerable,
                    ReclaimAction::DeleteAll {
                        paths: caches.iter().map(|c| format!("{lib}{}", c.0)).collect(),
                    },
                    Some(l("应用下次打开时会重建", "rebuilt when the app next runs")),
                    l(
                        "缓存、日志和窗口状态，删掉后应用会自己重建；应用和你的数据都留着",
                        "caches, logs and saved window state, which the app rebuilds; the app and your data stay",
                    ),
                    false,
                )
            };
            items[0].covers = vec![c.id.clone()];
            items.push(c);
        }
        let idle = days.filter(|d| *d >= 90.0).map(|d| d as i64);
        self.things.push(Thing {
            last_active: days.map(|d| self.ago(d + 0.2)),
            detail: idle.map(|n| l(&format!("{n} 天没打开"), &format!("unused for {n} days"))),
            items,
            ..Thing::new(
                format!("apps:{path}"),
                ThingKind::App,
                name,
                Some(path),
                gb(size) + data_bytes,
            )
        });
    }

    fn apps(&mut self) {
        self.app(MadeUpApp {
            name: "Docker",
            file: "Docker.app",
            size: 2.1,
            days: Some(41.0),
            data: &[
                ("Containers/com.docker.docker", 38.4),
                ("Group Containers/group.com.docker", 0.02),
                ("Caches/com.docker.docker", 0.31),
                ("Preferences/com.docker.docker.plist", 0.0001),
            ],
            caches: &[("Caches/com.docker.docker", 0.31)],
            app_store: false,
            warnings: vec![l(
                "它在系统里还装了组件（com.docker.vmnetd.plist、com.docker.socket），这里卸载不会动它们；有自带的卸载程序的话最好用它",
                "It installed system components (com.docker.vmnetd.plist, com.docker.socket) that uninstalling here leaves in place; use its own uninstaller if it has one",
            )],
        });
        self.app(MadeUpApp {
            name: "Steam",
            file: "Steam.app",
            size: 0.03,
            days: Some(263.0),
            data: &[
                ("Application Support/Steam", 27.3),
                ("Logs/Steam", 0.04),
                (
                    "Saved Application State/com.valvesoftware.steam.savedState",
                    0.0001,
                ),
            ],
            caches: &[
                ("Logs/Steam", 0.04),
                (
                    "Saved Application State/com.valvesoftware.steam.savedState",
                    0.0001,
                ),
            ],
            app_store: false,
            warnings: Vec::new(),
        });
        self.app(MadeUpApp {
            name: "Final Cut Pro",
            file: "Final Cut Pro.app",
            size: 5.9,
            days: Some(158.0),
            data: &[
                ("Containers/com.apple.FinalCut", 1.6),
                ("Caches/com.apple.FinalCut", 0.92),
                ("Preferences/com.apple.FinalCut.plist", 0.0001),
            ],
            caches: &[("Caches/com.apple.FinalCut", 0.92)],
            app_store: true,
            warnings: vec![l(
                "移到废纸篓时，访达会要管理员密码",
                "Finder will ask for an administrator password to move it to the Trash",
            )],
        });
        self.app(MadeUpApp {
            name: "Slack",
            file: "Slack.app",
            size: 0.52,
            days: Some(0.0),
            data: &[
                ("Application Support/Slack", 2.4),
                ("Caches/com.tinyspeck.slackmacgap.ShipIt", 0.25),
                ("HTTPStorages/com.tinyspeck.slackmacgap", 0.002),
                ("Preferences/com.tinyspeck.slackmacgap.plist", 0.0001),
            ],
            caches: &[
                ("Application Support/Slack/Cache", 0.96),
                ("Application Support/Slack/Code Cache", 0.31),
                ("Caches/com.tinyspeck.slackmacgap.ShipIt", 0.25),
            ],
            app_store: false,
            warnings: Vec::new(),
        });
        self.app(MadeUpApp {
            name: "Visual Studio Code",
            file: "Visual Studio Code.app",
            size: 0.62,
            days: Some(1.0),
            data: &[
                ("Application Support/Code", 1.8),
                ("Caches/com.microsoft.VSCode.ShipIt", 0.21),
                ("Preferences/com.microsoft.VSCode.plist", 0.0001),
            ],
            caches: &[
                ("Application Support/Code/CachedData", 0.64),
                ("Application Support/Code/Cache", 0.18),
                ("Caches/com.microsoft.VSCode.ShipIt", 0.21),
            ],
            app_store: false,
            warnings: vec![l(
                "用 Homebrew 装的：卸载后再运行 brew uninstall --cask visual-studio-code，Homebrew 才会忘掉它，命令行链接也会删掉",
                "Installed with Homebrew: run brew uninstall --cask visual-studio-code afterwards so Homebrew forgets it and removes its command-line links",
            )],
        });
        self.app(MadeUpApp {
            name: "Blender",
            file: "Blender.app",
            size: 1.9,
            days: Some(133.0),
            data: &[
                ("Application Support/Blender", 0.42),
                ("Caches/org.blenderfoundation.blender", 0.06),
            ],
            caches: &[("Caches/org.blenderfoundation.blender", 0.06)],
            app_store: false,
            warnings: Vec::new(),
        });
        self.app(MadeUpApp {
            name: "Zoom",
            file: "zoom.us.app",
            size: 0.61,
            days: Some(214.0),
            data: &[
                ("Application Support/zoom.us", 0.88),
                ("Logs/zoom.us", 0.12),
                ("Caches/us.zoom.xos", 0.19),
                ("Preferences/us.zoom.xos.plist", 0.0001),
            ],
            caches: &[("Logs/zoom.us", 0.12), ("Caches/us.zoom.xos", 0.19)],
            app_store: false,
            warnings: Vec::new(),
        });
        self.app(MadeUpApp {
            name: "Figma",
            file: "Figma.app",
            size: 0.45,
            days: Some(6.0),
            data: &[
                ("Application Support/Figma", 1.1),
                ("Preferences/com.figma.Desktop.plist", 0.0001),
            ],
            caches: &[
                ("Application Support/Figma/Cache", 0.52),
                ("Application Support/Figma/GPUCache", 0.03),
            ],
            app_store: false,
            warnings: Vec::new(),
        });
        self.app(MadeUpApp {
            name: "Unity Hub",
            file: "Unity Hub.app",
            size: 0.41,
            days: Some(301.0),
            data: &[("Application Support/UnityHub", 0.23), ("Logs/Unity", 0.02)],
            caches: &[("Logs/Unity", 0.02)],
            app_store: false,
            warnings: Vec::new(),
        });
    }

    // MARK: large files and browsers

    fn file(
        &self,
        rel: &str,
        size: f64,
        reason: String,
        days: f64,
        warnings: Vec<String>,
    ) -> ReclaimItem {
        let path = format!("{}/{}", self.h, rel);
        let mut w = warnings;
        if days < 7.0 {
            w.push(guards::recent_note(self.ago(days), fmt::now()));
        }
        let modified = fmt::ago(Some(self.ago(days)), fmt::now());
        ReclaimItem {
            warnings: w,
            ..ReclaimItem::new(
                format!("large:{path}"),
                paths::last_component(&path).to_string(),
                Some(path.clone()),
                gb(size),
                None,
                Tier::Yours,
                ReclaimAction::Trash { path },
                Some(l("从废纸篓放回", "put back from the Trash")),
                format!(
                    "{reason}{}",
                    l(
                        &format!(" · 修改于 {modified}"),
                        &format!(" · modified {modified}")
                    )
                ),
                false,
            )
        }
    }

    fn group(&mut self, id: &str, title: String, mut items: Vec<ReclaimItem>) {
        let bytes = items.iter().map(|i| i.bytes).sum();
        items.sort_by_key(|i| std::cmp::Reverse(i.bytes));
        self.things.push(Thing {
            detail: Some(match items.len() {
                1 => l("1 个", "1 item"),
                n => l(&format!("{n} 个"), &format!("{n} items")),
            }),
            items,
            ..Thing::new(
                format!("large:{id}"),
                ThingKind::LargeFile,
                title,
                None,
                bytes,
            )
        });
    }

    fn opened(&self, days: f64) -> String {
        let ago = fmt::ago(Some(self.ago(days)), fmt::now());
        l(&format!("上次打开 {ago}"), &format!("last opened {ago}"))
    }

    fn large_files(&mut self) {
        let from = |host: &str| {
            l(
                &format!("下载自 {host}"),
                &format!("downloaded from {host}"),
            )
        };
        let installed = |app: &str| {
            l(
                &format!("已经装了 {app}"),
                &format!("{app} is already installed"),
            )
        };
        self.group(
            "vm",
            l("虚拟机", "Virtual machines"),
            vec![self.file(
                "Parallels/Windows 11.pvm",
                38.4,
                self.opened(212.0),
                212.0,
                vec![l(
                    "虚拟机的整块磁盘：确认里面没有要留的东西",
                    "A whole virtual machine disk: make sure nothing in it is still needed",
                )],
            )],
        );
        self.group(
            "installer",
            l("安装包和磁盘映像", "Installers and disk images"),
            vec![
                self.file(
                    "Downloads/Xcode_26.1.xip",
                    11.9,
                    from("developer.apple.com"),
                    96.0,
                    Vec::new(),
                ),
                self.file(
                    "Downloads/ubuntu-24.04.3-live-server-arm64.iso",
                    2.9,
                    format!("{} · {}", from("ubuntu.com"), self.opened(140.0)),
                    141.0,
                    Vec::new(),
                ),
                self.file(
                    "Downloads/Docker.dmg",
                    0.62,
                    format!("{} · {}", installed("Docker"), from("desktop.docker.com")),
                    2.0,
                    Vec::new(),
                ),
                self.file(
                    "Downloads/Blender-4.5.3-macos-arm64.dmg",
                    0.41,
                    format!(
                        "{} · {}",
                        installed("Blender"),
                        from("download.blender.org")
                    ),
                    133.0,
                    Vec::new(),
                ),
                self.file(
                    "Downloads/Figma.dmg",
                    0.24,
                    format!("{} · {}", installed("Figma"), from("figma.com")),
                    61.0,
                    Vec::new(),
                ),
            ],
        );
        self.group(
            "video",
            l("视频", "Videos"),
            vec![
                self.file(
                    "Movies/Screen Recording 2026-03-14 at 10.02.11.mov",
                    7.4,
                    self.opened(238.0),
                    240.0,
                    Vec::new(),
                ),
                self.file(
                    "Desktop/conference-talk-raw.mp4",
                    4.8,
                    self.opened(51.0),
                    52.0,
                    Vec::new(),
                ),
                self.file(
                    "Downloads/drone-footage-4k.mp4",
                    3.2,
                    from("drive.google.com"),
                    174.0,
                    Vec::new(),
                ),
                self.file(
                    "Movies/Captures/gameplay-2026-07-02.mkv",
                    2.1,
                    String::new(),
                    130.0,
                    Vec::new(),
                ),
            ],
        );
        self.group(
            "archive",
            l("压缩包", "Archives"),
            vec![
                self.file(
                    "Documents/Photos Backup 2022.zip",
                    9.1,
                    self.opened(402.0),
                    410.0,
                    Vec::new(),
                ),
                self.file(
                    "Downloads/dataset-v2.tar.gz",
                    5.6,
                    from("huggingface.co"),
                    88.0,
                    Vec::new(),
                ),
            ],
        );
        self.group(
            "model",
            l("模型权重", "Model weights"),
            vec![
                self.file(
                    "models/sdxl-base-1.0",
                    6.9,
                    String::new(),
                    160.0,
                    Vec::new(),
                ),
                self.file(
                    "Downloads/whisper-large-v3.gguf",
                    3.1,
                    from("huggingface.co"),
                    120.0,
                    Vec::new(),
                ),
            ],
        );
        self.group(
            "other",
            l("其他大文件", "Other large files"),
            vec![self.file(
                "workspace/analytics/events-2025.parquet",
                2.4,
                String::new(),
                75.0,
                Vec::new(),
            )],
        );
        // Reasons start with " · " when nothing else is known.
        for t in &mut self.things {
            if t.kind == ThingKind::LargeFile {
                for i in &mut t.items {
                    if let Some(rest) = i.reason.strip_prefix(" · ") {
                        i.reason = rest.to_string();
                    }
                }
            }
        }
    }

    fn profile(&mut self, sup: &str, p: Profile<'_>) {
        let Profile {
            title,
            dir,
            app,
            days,
            cache,
            history,
            downloads,
            cookies,
            forms,
            sessions,
            firefox,
            gone,
        } = p;
        let path = format!("{sup}{dir}");
        let sync = if firefox {
            l(
                "只清这台 Mac 上的；开了同步的话，其他设备上的不受影响",
                "only on this Mac; with sync on, your other devices keep theirs",
            )
        } else {
            l(
                "只清这台 Mac 上的；开了同步的话，账号里的记录要在网上另外删",
                "only on this Mac; with sync on, delete your account's copy online too",
            )
        };
        let erase = |kind: &str, label: String, n: i64, reason: String, warnings: Vec<String>| {
            ReclaimItem {
                warnings,
                app: app.map(str::to_string),
                records: Some(n as usize),
                ..ReclaimItem::new(
                    format!("browser:{kind}:{path}"),
                    label,
                    None,
                    0,
                    None,
                    Tier::Erase,
                    ReclaimAction::Erase {
                        db: format!("{path}/History"),
                        sql: Vec::new(),
                    },
                    None,
                    reason,
                    false,
                )
            }
        };
        let mut items: Vec<ReclaimItem> = Vec::new();
        if history > 0 {
            let n = fmt::count(history);
            items.push(erase(
                "history",
                if firefox { l("浏览和下载记录", "Browsing and download history") } else { l("浏览记录", "Browsing history") },
                history,
                if firefox {
                    l(
                        &format!("{n} 个网址的访问记录，包括下载列表；书签不动"),
                        &format!("visits to {n} addresses, the downloads list included; bookmarks stay"),
                    )
                } else {
                    l(
                        &format!("{n} 个网址的访问记录，还有搜索词、常去的网站和地址栏建议"),
                        &format!("visits to {n} addresses, plus search terms, top sites and address-bar suggestions"),
                    )
                },
                vec![sync],
            ));
        }
        if downloads > 0 {
            let n = fmt::count(downloads);
            items.push(erase(
                "downloads",
                l("下载记录", "Download history"),
                downloads,
                l(
                    &format!("下载列表里的 {n} 条记录；下载下来的文件不动"),
                    &format!("{n} entries in the downloads list; the files themselves stay"),
                ),
                Vec::new(),
            ));
        }
        if cookies > 0 {
            let n = fmt::count(cookies);
            items.push(erase(
                "cookies",
                String::from("Cookie"),
                cookies,
                l(
                    &format!("网站存在浏览器里的 {n} 个 Cookie，用来记住登录和跟踪访问"),
                    &format!("{n} cookies websites keep to remember logins and follow visits"),
                ),
                vec![l(
                    "清掉后所有网站都要重新登录",
                    "signs you out of every website",
                )],
            ));
        }
        if forms > 0 {
            let n = fmt::count(forms);
            items.push(erase(
                "forms",
                l("表单自动填充记录", "Autofill form entries"),
                forms,
                l(
                    &format!("在网页表单里输过的 {n} 条内容；保存的密码、地址和银行卡不动"),
                    &format!(
                        "{n} things typed into web forms; saved passwords, addresses and cards stay"
                    ),
                ),
                Vec::new(),
            ));
        }
        if sessions {
            items.push(ReclaimItem {
                warnings: vec![l("下次打开浏览器不会再恢复上次的标签页", "the browser won't reopen your last tabs")],
                app: app.map(str::to_string),
                ..ReclaimItem::new(
                    format!("browser:sessions:{path}"),
                    l("上次打开的标签页", "Last session's tabs"),
                    None,
                    2_400_000,
                    None,
                    Tier::Erase,
                    ReclaimAction::DeleteAll { paths: vec![format!("{path}/Sessions")] },
                    None,
                    l(
                        "浏览器用来恢复上次的窗口、标签页和最近关闭的标签页",
                        "what the browser uses to reopen your last windows, tabs and recently closed tabs",
                    ),
                    false,
                )
            });
        }
        if cache > 0.0 {
            items.push(ReclaimItem {
                app: app.map(str::to_string),
                ..ReclaimItem::new(
                    format!("browser:cache:{path}"),
                    l("缓存", "Cache"),
                    None,
                    gb(cache),
                    None,
                    Tier::Regenerable,
                    ReclaimAction::DeleteAll {
                        paths: vec![format!("{path}/Cache")],
                    },
                    Some(l("浏览网页时会重新下载", "downloaded again as you browse")),
                    l(
                        "网页的图片、脚本和离线缓存；登录状态和设置都不受影响",
                        "images, scripts and offline caches of web pages; logins and settings stay",
                    ),
                    false,
                )
            });
        }
        self.things.push(Thing {
            last_active: Some(self.ago(days)),
            detail: gone.then(|| {
                l(
                    "应用已经删掉，这些是它留下的",
                    "the app is gone; this is what it left",
                )
            }),
            items,
            ..Thing::new(
                format!("browser:{path}"),
                ThingKind::Browser,
                title,
                Some(path),
                gb(cache) + gb(0.3),
            )
        });
    }

    fn browsers(&mut self) {
        let sup = format!("{}/Library/Application Support/", self.h);
        self.profile(
            &sup,
            Profile {
                title: "Google Chrome",
                dir: "Google/Chrome/Default",
                app: Some("/Applications/Google Chrome.app"),
                days: 0.0,
                cache: 6.8,
                history: 24_318,
                downloads: 412,
                cookies: 3_166,
                forms: 287,
                sessions: true,
                firefox: false,
                gone: false,
            },
        );
        self.profile(
            &sup,
            Profile {
                title: "Firefox",
                dir: "Firefox/Profiles/x7k2p9qa.default-release",
                app: Some("/Applications/Firefox.app"),
                days: 23.0,
                cache: 0.92,
                history: 6_844,
                downloads: 0,
                cookies: 1_207,
                forms: 96,
                sessions: true,
                firefox: true,
                gone: false,
            },
        );
        self.profile(
            &sup,
            Profile {
                title: "Brave",
                dir: "BraveSoftware/Brave-Browser/Default",
                app: None,
                days: 290.0,
                cache: 0.18,
                history: 1_204,
                downloads: 37,
                cookies: 388,
                forms: 0,
                sessions: false,
                firefox: false,
                gone: true,
            },
        );
        let safari = format!("{}/Library/Safari", self.h);
        self.things.push(Thing {
            last_active: Some(self.ago(4.0)),
            items: vec![
                ReclaimItem {
                    app: Some("/Applications/Safari.app".into()),
                    ..ReclaimItem::new(
                        format!("browser:cache:{safari}"),
                        l("缓存", "Cache"),
                        None,
                        gb(0.31),
                        None,
                        Tier::Regenerable,
                        ReclaimAction::DeleteAll { paths: vec![format!("{}/Library/Caches/com.apple.Safari", self.h)] },
                        Some(l("浏览网页时会重新下载", "downloaded again as you browse")),
                        l("网页的图片、脚本和离线缓存；登录状态和设置都不受影响", "images, scripts and offline caches of web pages; logins and settings stay"),
                        false,
                    )
                },
                ReclaimItem {
                    records: Some(5_902),
                    ..ReclaimItem::new(
                        format!("browser:history:{safari}"),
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
                    )
                },
                ReclaimItem::new(
                    format!("browser:cookies:{safari}"),
                    l("Cookie 和网站数据", "Cookies and website data"),
                    None,
                    0,
                    None,
                    Tier::Guide,
                    ReclaimAction::None,
                    None,
                    l("在 Safari 里清：「设置」→「隐私」→「管理网站数据…」→「全部移除」", "In Safari: Settings → Privacy → Manage Website Data… → Remove All"),
                    false,
                ),
            ],
            ..Thing::new(format!("browser:{safari}"), ThingKind::Browser, "Safari", Some(safari), gb(0.64))
        });
    }

    // MARK: app data and system

    fn app_data(&mut self) {
        let apps = [
            (
                "/Library/Containers/com.tencent.xinWeChat",
                l("微信", "WeChat"),
                48.2,
                "在微信里打开 设置 → 通用 → 存储空间 清理聊天文件",
                "In WeChat: Settings → General → Storage",
            ),
            (
                "/Library/Application Support/MobileSync/Backup",
                l("iPhone 备份", "iPhone backups"),
                31.7,
                "在 访达 → 你的 iPhone → 管理备份 里删除旧备份",
                "Finder → your iPhone → Manage Backups",
            ),
            (
                "/Library/Application Support/Claude/vm_bundles",
                l("Claude 虚拟机镜像", "Claude VM bundles"),
                9.8,
                "Claude 桌面版运行代码用的虚拟机，删了会重新下载",
                "VM images used by the Claude app; re-downloaded if removed",
            ),
            (
                "/Library/Application Support/Google/Chrome",
                String::from("Chrome"),
                6.4,
                "在 Chrome 设置 → 隐私 → 清除浏览数据 里清缓存；不要直接删这个文件夹",
                "Use Chrome's Clear browsing data; don't delete the folder",
            ),
            (
                "/Library/Application Support/LarkShell",
                l("飞书", "Lark"),
                4.3,
                "在飞书 设置 → 通用 → 清理缓存",
                "In Lark: Settings → General → Clear cache",
            ),
        ];
        for (rel, title, size, zh, en) in apps {
            let path = format!("{}{rel}", self.h);
            self.things.push(Thing {
                detail: Some(l(zh, en)),
                items: vec![ReclaimItem::new(
                    format!("app:{path}"),
                    title.clone(),
                    Some(path.clone()),
                    gb(size),
                    None,
                    Tier::Guide,
                    ReclaimAction::None,
                    None,
                    l(zh, en),
                    false,
                )],
                ..Thing::new(
                    format!("app:{path}"),
                    ThingKind::AppData,
                    title,
                    Some(path),
                    gb(size),
                )
            });
        }
    }

    fn system(&mut self, volume: &VolumeInfo, hidden: u64, other_volumes: u64) {
        let trash = format!("{}/.Trash", self.h);
        self.things.push(Thing {
            detail: Some(l(
                "放进废纸篓的东西还占着空间，清空后才会腾出",
                "items in the Trash still use space until it is emptied",
            )),
            items: vec![ReclaimItem::new(
                "system:trash",
                l("清空废纸篓", "Empty Trash"),
                Some(trash.clone()),
                gb(3.2),
                None,
                Tier::Yours,
                command(&["true"]),
                None,
                l("这些是你之前删掉的文件", "files you deleted earlier"),
                false,
            )],
            ..Thing::new(
                "system:trash",
                ThingKind::System,
                l("废纸篓", "Trash"),
                Some(trash),
                gb(3.2),
            )
        });
        self.things.push(Thing {
            detail: Some(l(
                "2 个系统快照（更新或时间机器创建）。快照占用的空间扫描不到；有快照时，删掉文件也不会立刻腾出空间。",
                "2 system snapshots. Their space can't be measured by scanning, and deleted files stay allocated while a snapshot holds them.",
            )),
            ..Thing::new("system:snapshots", ThingKind::System, l("本地快照", "Local snapshots"), None, 0)
        });
        let scanned = volume.data_used - hidden;
        self.things.push(Thing {
            detail: Some(l(
                &format!(
                    "数据卷已用 {} − 扫描到 {}：快照占用、没有权限读的目录（12 个）等。可清除空间约 {}，macOS 需要时会自动释放。",
                    fmt::bytes(volume.data_used),
                    fmt::bytes(scanned),
                    fmt::bytes(volume.purgeable())
                ),
                &format!(
                    "data volume used {} − scanned {}: snapshot space, unreadable folders (12), etc. About {} is purgeable; macOS frees it when needed.",
                    fmt::bytes(volume.data_used),
                    fmt::bytes(scanned),
                    fmt::bytes(volume.purgeable())
                ),
            )),
            ..Thing::new("system:hidden", ThingKind::System, l("数据卷里扫描不到的部分", "Not visible to the scan"), None, hidden)
        });
        self.things.push(Thing {
            detail: Some(l(
                "同一块盘上的 macOS 系统卷、交换文件、Preboot、Recovery 等，由系统管理",
                "the sealed macOS volume, swap, Preboot, Recovery…, managed by macOS",
            )),
            ..Thing::new(
                "system:volumes",
                ThingKind::System,
                l("系统卷和虚拟内存", "System, VM and other volumes"),
                None,
                other_volumes,
            )
        });
    }

    // MARK: index and history

    /// The home folder as a tree: every thing and item with a path, plus the usual folders.
    fn tree(&self) -> Option<Arc<ScanTree>> {
        let h = &self.h;
        let mut folders: HashMap<String, u64> = [
            (
                format!("{h}/Pictures/Photos Library.photoslibrary"),
                gb(118.0),
            ),
            (format!("{h}/Downloads"), gb(57.0)),
            (format!("{h}/Documents"), gb(41.0)),
            (format!("{h}/Movies"), gb(24.0)),
            (format!("{h}/Desktop"), gb(14.0)),
            (format!("{h}/Music"), gb(8.0)),
            (format!("{h}/Library/Application Support"), gb(38.0)),
            (format!("{h}/Library/Group Containers"), gb(12.0)),
            (format!("{h}/Library/Caches"), gb(9.0)),
            (format!("{h}/workspace"), gb(6.0)),
        ]
        .into();
        let mut folded: BTreeSet<String> =
            BTreeSet::from([format!("{h}/Pictures/Photos Library.photoslibrary")]);
        for (p, b) in &self.app_folders {
            *folders.entry(p.clone()).or_insert(0) += *b;
        }
        // Large files have no folder of their own: each file is in the index by itself.
        for t in self
            .things
            .iter()
            .filter(|t| t.kind == ThingKind::LargeFile)
        {
            for i in &t.items {
                if let Some(p) = &i.path {
                    *folders.entry(p.clone()).or_insert(0) += i.bytes;
                }
            }
        }
        // Browser profiles sit inside app data, which is already counted.
        for t in self
            .things
            .iter()
            .filter(|t| t.kind != ThingKind::App && t.kind != ThingKind::Browser)
        {
            let Some(tp) = &t.path else { continue };
            let prefix = format!("{tp}/");
            let mut inside_bytes: u64 = 0;
            for i in &t.items {
                let Some(p) = i.path.as_deref().filter(|p| p.starts_with(&prefix)) else {
                    continue;
                };
                *folders.entry(p.to_string()).or_insert(0) += i.bytes;
                inside_bytes += i.bytes;
                let name = paths::last_component(p);
                if [".venv", "node_modules", ".next", ".build"].contains(&name)
                    || i.id.starts_with("dd:")
                {
                    folded.insert(p.to_string());
                }
            }
            let rest = t.bytes.saturating_sub(inside_bytes);
            *folders.entry(tp.clone()).or_insert(0) += rest;
        }
        ScanTree::synthetic(h, &folders, &folded, self.ago(1.0)).map(Arc::new)
    }

    /// Two weeks of growth thing by thing, ending at today's numbers. The chart's bars are
    /// their sums, so a day's bars and its breakdown agree.
    fn history(&self, free: u64) -> (Vec<DayPoint>, Vec<ThingPoint>) {
        let kinds = [
            ThingKind::Project,
            ThingKind::Media,
            ThingKind::DevCache,
            ThingKind::Model,
            ThingKind::AppData,
        ];
        // A cache cleaned up today: only the older days have it.
        let mut shown: Vec<&Thing> = self
            .things
            .iter()
            .filter(|t| kinds.contains(&t.kind))
            .collect();
        let yarn = Thing::new(
            "cache:yarn",
            ThingKind::DevCache,
            "Yarn cache",
            Some(format!("{}/Library/Caches/Yarn", self.h)),
            gb(3.8),
        );
        shown.push(&yarn);
        let mut out: Vec<DayPoint> = Vec::new();
        let mut rows: Vec<ThingPoint> = Vec::new();
        let days: i64 = 14;
        for d in 0..days {
            let back = days - 1 - d;
            let day = Store::today(self.ago(back as f64));
            for (i, t) in shown.iter().enumerate() {
                let Some(s) = self.share(t, i, back) else {
                    continue;
                };
                rows.push(ThingPoint {
                    day: day.clone(),
                    thing_id: t.id.clone(),
                    kind: t.kind.as_str().to_string(),
                    title: t.title.clone(),
                    bytes: (t.bytes as f64 * s) as u64,
                });
            }
            for kind in kinds {
                let total: u64 = rows
                    .iter()
                    .filter(|r| r.day == day && r.kind == kind.as_str())
                    .map(|r| r.bytes)
                    .sum();
                if total > 0 {
                    out.push(DayPoint {
                        day: day.clone(),
                        kind: kind.as_str().to_string(),
                        bytes: total,
                    });
                }
            }
            let f = d as f64 / (days - 1) as f64;
            let free_gb = free as f64 / 1e9 + 78.0 * (1.0 - f) + 4.0 * (d as f64).sin();
            out.push(DayPoint {
                day,
                kind: "free".into(),
                bytes: (free_gb * 1e9) as u64,
            });
        }
        (out, rows)
    }

    /// A thing's size `back` days ago as a share of today's; nil when it wasn't there yet (or anymore).
    fn share(&self, t: &Thing, i: usize, back: i64) -> Option<f64> {
        let w = format!("project:{}/workspace/", self.h);
        match t.id.as_str() {
            "model:ollama" => Some(if back == 0 {
                1.0
            } else if back < 9 {
                0.875
            } else {
                0.76
            }), // models pulled today and 9 days ago
            "model:hf" => Some(if back < 6 { 1.0 } else { 0.7 }),
            "cache:yarn" => (back != 0).then_some(1.0),
            id if id == format!("{w}agent-playground") => {
                (back < 3).then(|| [1.0, 0.55, 0.3][back as usize])
            } // started 3 days ago
            id if id == format!("{w}storyboard-ai") => Some(if back < 2 { 1.0 } else { 0.62 }),
            id if id == format!("{w}comfy-workflows") => Some(if back < 9 { 1.0 } else { 0.8 }),
            id if id == format!("media:{}/Movies/promo-video", self.h) => {
                (back <= 8).then_some(1.0)
            }
            id if id == format!("media:{}/workspace/explainer-ep3", self.h) => {
                (back <= 1).then_some(1.0)
            } // rendered yesterday
            _ => {
                // Projects nobody works on keep their size; caches, models and app data creep up.
                if t.kind == ThingKind::Project {
                    return Some(1.0);
                }
                Some(1.0 - [0.04, 0.18, 0.3, 0.1, 0.4, 0.22][i % 6] * back as f64 / 13.0)
            }
        }
    }
}
