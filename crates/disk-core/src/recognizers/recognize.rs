//! Runs every recognizer over a tree.

use std::collections::HashSet;

use crate::model::{Planner, ReclaimAction, RecognizeContext, Report, Thing, Tier};
use crate::{
    fmt,
    insights::ActivityIndex,
    privacy,
    tree::ScanTree,
    volume::{ExternalVolume, VolumeInfo},
};

#[allow(unused_imports)]
use crate::model::Planner as _Planner;

use super::app::AppRecognizer;
use super::browser::BrowserRecognizer;
use super::dev_cache::DevCacheRecognizer;
use super::frames::FrameSequenceRecognizer;
use super::info::{AppDataRecognizer, ModelRecognizer, SystemRecognizer};
use super::large_file::LargeFileRecognizer;
use super::project::ProjectRecognizer;

/// `skip`: data-volume folders whose files must not be read (they would raise a privacy prompt).
pub fn all(tree: &ScanTree, sleep_after_days: i64, skip: &[String], log: &dyn Fn(&str)) -> Report {
    let volume = VolumeInfo::of(crate::firmlinks::DATA_ROOT);
    log(&fmt::l(
        "读取活跃度信号（Claude Code、Codex、shell 历史）…",
        "Reading activity signals (Claude Code, Codex, shell history)…",
    ));
    let activity = ActivityIndex::new();
    let mut ctx = RecognizeContext::new(
        tree,
        &activity,
        fmt::now(),
        sleep_after_days,
        crate::paths::home_dir(),
    );
    ctx.off_limits = skip
        .iter()
        .map(|s| crate::firmlinks::user_path(s))
        .collect();
    log(&fmt::l("识别项目…", "Finding projects…"));
    let (projects, venvs) = ProjectRecognizer::recognize(&ctx);
    let pre_venvs: HashSet<String> = projects
        .iter()
        .flat_map(|t| t.items.iter())
        .filter(|i| i.preselected && i.label == "venv")
        .map(|i| i.id.clone())
        .collect();
    log(&fmt::l("识别渲染帧…", "Finding render frames…"));
    let media = FrameSequenceRecognizer::recognize(&ctx);
    log(&fmt::l("识别开发缓存…", "Finding dev caches…"));
    let caches = DevCacheRecognizer::recognize(&ctx, &venvs, &pre_venvs, log);
    let models = ModelRecognizer::recognize(&ctx);
    let apps = AppDataRecognizer::recognize(&ctx);
    let system = SystemRecognizer::recognize(&ctx, &volume);
    log(&fmt::l("识别已安装的应用…", "Finding installed apps…"));
    let app_list = AppRecognizer::installed(&[
        "/Applications".to_string(),
        format!("{}/Applications", ctx.home),
    ]);
    let installed = AppRecognizer::recognize_with_installed(&ctx, &app_list, None, &[], &[]);
    let app_caches: Vec<String> = installed
        .iter()
        .flat_map(|t| t.items.iter())
        .filter(|i| i.tier == Tier::Regenerable)
        .flat_map(|i| i.action.paths().into_iter().map(String::from))
        .collect();
    // Installed apps, then the newer kinds, go last, so the numbers `broom things` gives everything else stay put.
    let mut all: Vec<Thing> = projects
        .into_iter()
        .chain(media)
        .chain(caches)
        .chain(models)
        .chain(apps)
        .chain(system)
        .chain(installed)
        .collect();
    log(&fmt::l("查找其他大文件…", "Finding other large files…"));
    // Only what nothing else lists: every item's own path and whatever its action removes.
    let covered: Vec<String> = all
        .iter()
        .flat_map(|t| t.items.iter())
        .flat_map(|i| {
            i.path
                .iter()
                .cloned()
                .chain(i.action.paths().into_iter().map(String::from))
        })
        .collect();
    all.extend(LargeFileRecognizer::recognize(
        &ctx,
        &covered,
        Some(&app_list),
    ));
    log(&fmt::l("查看浏览器…", "Looking at browsers…"));
    // An app's own caches item may already hold a browser's cache folder.
    all.extend(BrowserRecognizer::recognize(
        &ctx,
        Some(&app_list),
        &app_caches,
    ));
    log(&fmt::l(
        "精确计算含共享数据的大项…",
        "Measuring items that share data…",
    ));
    refine_shared(&mut all, &ctx.off_limits);
    Report::new(
        fmt::now(),
        volume.total,
        volume.free,
        tree.unique_total(),
        all,
    )
}

/// The recognizers that make sense on an external disk: projects and render frames. Caches,
/// models and app data live in the home folder and stay on the startup disk. The disk's
/// top-level hidden folders (`.Trashes`, `.Spotlight-V100`, and dot folders moved off the home
/// folder such as `.vscode-server`) are left out, as in the home folder.
pub fn external(
    tree: &ScanTree,
    volume: &ExternalVolume,
    sleep_after_days: i64,
    log: &dyn Fn(&str),
) -> Report {
    log(&fmt::l(
        "读取活跃度信号（Claude Code、Codex、shell 历史）…",
        "Reading activity signals (Claude Code, Codex, shell history)…",
    ));
    let activity = ActivityIndex::new();
    let mut ctx = RecognizeContext::new(
        tree,
        &activity,
        fmt::now(),
        sleep_after_days,
        crate::paths::home_dir(),
    );
    ctx.allow_any_path = true;
    if let Some(root) = tree.find(&volume.path) {
        ctx.off_limits = tree
            .children(root)
            .iter()
            .filter(|&&c| tree.name(c).starts_with('.'))
            .map(|&c| tree.path(c))
            .collect();
    }
    log(&fmt::l("识别项目…", "Finding projects…"));
    let (projects, _) = ProjectRecognizer::recognize(&ctx);
    log(&fmt::l("识别渲染帧…", "Finding render frames…"));
    let mut media = FrameSequenceRecognizer::recognize(&ctx);
    // Moving to the Trash on this disk frees nothing until the Trash is emptied.
    for t in media.iter_mut() {
        for i in t
            .items
            .iter_mut()
            .filter(|i| matches!(i.action, ReclaimAction::Trash { .. }))
        {
            i.warnings.push(fmt::l(
                "会移到这块盘的废纸篓，清倒废纸篓后才腾出空间",
                "goes to this disk's Trash; space is freed when the Trash is emptied",
            ));
        }
    }
    let mut all: Vec<Thing> = projects.into_iter().chain(media).collect();
    log(&fmt::l(
        "精确计算含共享数据的大项…",
        "Measuring items that share data…",
    ));
    refine_shared(&mut all, &ctx.off_limits);
    let v = VolumeInfo::of(&volume.path);
    Report::new(fmt::now(), v.total, v.free, tree.unique_total(), all)
}

/// Items whose data is partly shared (clones / hard links) get an exact "what deleting this
/// alone frees" by scanning all qualifying roots in a single parallel `SharedAccounting` pass.
fn refine_shared(things: &mut [Thing], off_limits: &[String]) {
    let mut targets: Vec<(usize, usize, String)> = Vec::new();
    for (ti, t) in things.iter().enumerate() {
        for (ii, i) in t.items.iter().enumerate() {
            if !i.estimate_is_lower_bound || i.bytes <= i.estimate + 50_000_000 {
                continue;
            }
            let ReclaimAction::Delete { path } = &i.action else {
                continue;
            };
            if privacy::is_inside(path, off_limits) {
                continue;
            }
            targets.push((ti, ii, path.clone()));
        }
    }
    if targets.is_empty() {
        return;
    }
    let paths: Vec<String> = targets.iter().map(|(_, _, p)| p.clone()).collect();
    let Some(acct) = crate::shared_accounting::SharedAccounting::new(&paths) else {
        return;
    };
    let mut single = HashSet::with_capacity(1);
    for (root_idx, (ti, ii, _)) in targets.into_iter().enumerate() {
        single.clear();
        single.insert(root_idx);
        let f = acct.freed(&single);
        let i = &mut things[ti].items[ii];
        i.estimate = f.total();
        i.estimate_is_lower_bound = false;
        if f.total() < 1_000_000 {
            i.preselected = false;
        }
        if f.trapped >= 10_000_000 {
            i.warnings.push(fmt::l(
                &format!(
                    "其中 {} 和别处共享（克隆或硬链接），单删这一项腾不出来",
                    fmt::bytes(f.trapped)
                ),
                &format!(
                    "{} is shared with other places and stays allocated",
                    fmt::bytes(f.trapped)
                ),
            ));
        }
    }
}

/// What the preselection of a report frees.
pub fn preselected(report: &Report) -> u64 {
    Planner::plan(&report.things, None).freed
}
