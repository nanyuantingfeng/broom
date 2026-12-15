//! broom — Broom command line.
//!
//!   broom scan [paths…] [--threads N]      full scan (default: whole data volume), saves the index
//!   broom top [path] [-n N]                biggest items under a path, from the index
//!   broom things [disk] [--rescan] [--json] what is using space and what can be reclaimed
//!   broom reclaim [disk] [--select 1,2] [--add 3] [--remove 4] [--yes]
//!                                        disk: an external disk's mount point, /Volumes/<name>
//!   broom hibernate <project> [--yes]      delete a project's rebuildable artifacts
//!   broom wake <project>                   show how to restore a hibernated project
//!   broom apps                             installed apps with the data they keep
//!   broom uninstall <app> [--keep-app] [--yes]
//!                                        an app and its data to the Trash, or only its caches
//!   broom journal                          what was done
//!   broom bench [path]                     scanner speed by thread count

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use disk_core::agent_sessions::{self, AgentKind, SessionEntryKind};
use disk_core::fastscan::{self, ScanOptions, ScanProgress};
use disk_core::fmt::{self as f, bytes, l, now, tilde};
use disk_core::live_index::{CatchUp, DiskWatcher, LiveIndex};
use disk_core::model::{Plan, Planner, ReclaimAction, ReclaimItem, Report, Thing, ThingKind, Tier};
use disk_core::reclaim::{Executor, Status};
use disk_core::recognizers::recognize::{all as recognize_all, external as recognize_external};
use disk_core::report_store as rs;
use disk_core::store::{self, Store, Value};
use disk_core::tree::{NodeID, ScanTree};
use disk_core::volume::{self, ExternalVolume, VolumeInfo};
use disk_core::{firmlinks, paths, privacy};

const TIER_MARK: [(Tier, &str); 5] = [
    (Tier::Lossless, "◆"),
    (Tier::Regenerable, "●"),
    (Tier::Yours, "○"),
    (Tier::Erase, "✕"),
    (Tier::Guide, "·"),
];

fn mark(tier: Tier) -> &'static str {
    TIER_MARK.iter().find(|m| m.0 == tier).map_or("·", |m| m.1)
}

struct Args {
    positional: Vec<String>,
    flags: HashSet<String>,
    values: HashMap<String, String>,
}

impl Args {
    fn parse(argv: &[String]) -> Args {
        let mut a = Args {
            positional: Vec::new(),
            flags: HashSet::new(),
            values: HashMap::new(),
        };
        let mut i = 0;
        while i < argv.len() {
            let arg = &argv[i];
            if arg.starts_with('-') {
                let key = arg.trim_matches('-').to_string();
                let takes_value = ["threads", "n", "select", "add", "remove", "days", "agent"]
                    .contains(&key.as_str());
                if takes_value && i + 1 < argv.len() {
                    a.values.insert(key, argv[i + 1].clone());
                    i += 1;
                } else {
                    a.flags.insert(key);
                }
            } else {
                a.positional.push(arg.clone());
            }
            i += 1;
        }
        a
    }

    fn has(&self, f: &str) -> bool {
        self.flags.contains(f)
    }

    fn value(&self, k: &str) -> Option<&str> {
        self.values.get(k).map(String::as_str)
    }

    fn ints(&self, k: &str) -> Vec<i64> {
        self.value(k)
            .map(|v| v.split(',').filter_map(|s| s.parse().ok()).collect())
            .unwrap_or_default()
    }

    fn number(&self, k: &str) -> Option<i64> {
        self.value(k).and_then(|v| v.parse().ok())
    }
}

fn err(s: &str) {
    let _ = writeln!(std::io::stderr(), "{s}");
}

/// `~` at the start of a path stands for the home folder.
fn expand(p: &str) -> String {
    if p == "~" {
        paths::home_dir()
    } else if let Some(rest) = p.strip_prefix("~/") {
        paths::append(&paths::home_dir(), rest)
    } else {
        p.to_string()
    }
}

fn fmt_count(n: u64) -> String {
    if n >= 10_000 {
        if f::is_chinese() {
            format!("{:.0} 万", n as f64 / 1e4)
        } else {
            format!("{:.1}M", n as f64 / 1e6)
        }
    } else {
        n.to_string()
    }
}

fn scan_with_progress(roots: &[String], threads: usize) -> Option<ScanTree> {
    let o = ScanOptions {
        skip: privacy::roots_to_skip(),
        threads,
        ..ScanOptions::default()
    };
    let start = std::time::Instant::now();
    let is_tty = unsafe { libc::isatty(libc::STDERR_FILENO) != 0 };
    let progress: Option<Box<dyn FnMut(ScanProgress) + Send>> =
        Some(Box::new(move |p: ScanProgress| {
            if !is_tty {
                return;
            }
            let t = start.elapsed().as_secs_f64();
            err(&format!(
                "\x1b[2K\r{}\x1b[1A",
                l(
                    &format!(
                        "扫描中 {} 个文件 · {} · {:.0} 秒",
                        fmt_count(p.files),
                        bytes(p.bytes),
                        t
                    ),
                    &format!(
                        "Scanning {} files · {} · {:.0}s",
                        fmt_count(p.files),
                        bytes(p.bytes),
                        t
                    ),
                )
            ));
        }));
    let tree = ScanTree::scan(roots, None, &o, None, progress);
    if is_tty {
        err("\x1b[2K\r");
    }
    tree
}

fn full_scan() -> Option<ScanTree> {
    // Events from here on are replayed next time, so changes made during the scan are not lost.
    let start_id = DiskWatcher::current_event_id();
    let tree = scan_with_progress(&[firmlinks::DATA_ROOT.to_string()], 0);
    if let Some(tree) = &tree {
        LiveIndex::stamp(tree, start_id);
        let s = tree.stats();
        err(&l(
            &format!(
                "扫描完成：{} 个文件，{} 个目录，{:.1} 秒",
                fmt_count(s.files),
                fmt_count(s.dirs),
                s.scan_seconds
            ),
            &format!(
                "Scanned {} files, {} folders in {:.1}s",
                fmt_count(s.files),
                fmt_count(s.dirs),
                s.scan_seconds
            ),
        ));
        if let Err(e) = store::ensure().and_then(|()| tree.save(&index_path())) {
            err(&l(
                &format!("索引没能保存：{e}"),
                &format!("Could not save the index: {e}"),
            ));
        }
    }
    tree
}

fn index_path() -> std::path::PathBuf {
    store::index_path(&VolumeInfo::of(firmlinks::DATA_ROOT).uuid)
}

fn age_text(seconds: f64) -> String {
    let m = (seconds / 60.0) as i64;
    if m < 60 {
        l(&format!("{m} 分钟前"), &format!("{m} min ago"))
    } else if m < 48 * 60 {
        l(&format!("{} 小时前", m / 60), &format!("{} h ago", m / 60))
    } else {
        l(
            &format!("{} 天前", m / 1440),
            &format!("{} days ago", m / 1440),
        )
    }
}

/// Loads the saved index and brings it up to date from FSEvents; scans if that is not possible.
fn load_tree(max_age: f64, rescan: bool) -> Option<ScanTree> {
    if !rescan && let Ok(t) = ScanTree::load(&index_path()) {
        let age = now() - t.stats().created_at;
        if LiveIndex::can_resume(&t) {
            let start = std::time::Instant::now();
            match LiveIndex::catch_up(&t, 30.0) {
                CatchUp::Current { changed } => {
                    err(&l(
                        &format!(
                            "索引（{}）已按文件系统事件更新 {changed} 处，用时 {:.1} 秒",
                            age_text(age),
                            start.elapsed().as_secs_f64()
                        ),
                        &format!(
                            "Index from {} caught up with {changed} changes in {:.1}s",
                            age_text(age),
                            start.elapsed().as_secs_f64()
                        ),
                    ));
                    let _ = t.save(&index_path());
                    return Some(t);
                }
                CatchUp::NeedsRescan(why) => {
                    err(&l(
                        &format!("索引没法增量更新（{why}），重新扫描"),
                        &format!("Cannot update the index incrementally ({why}); rescanning"),
                    ));
                    return full_scan();
                }
            }
        }
        if age < max_age {
            err(&l(
                &format!(
                    "使用 {} 分钟前的索引（--rescan 重新扫描）",
                    (age / 60.0) as i64
                ),
                &format!(
                    "Using the index from {} min ago (--rescan to refresh)",
                    (age / 60.0) as i64
                ),
            ));
            return Some(t);
        }
    }
    full_scan()
}

// ---- printing

/// What an item clears: records for erased ones ("17,685 records"), otherwise its size.
fn amount(i: &ReclaimItem) -> String {
    if let Some(n) = i.records {
        let n = n as i64;
        return if n == 1 {
            "1 record".to_string()
        } else {
            l(
                &format!("{} 条", f::count(n)),
                &format!("{} records", f::count(n)),
            )
        };
    }
    if i.tier == Tier::Guide && i.bytes == 0 {
        return String::new();
    }
    format!(
        "{}{}",
        bytes(i.estimate),
        if i.estimate_is_lower_bound { "+" } else { "" }
    )
}

struct Numbered {
    number: i64,
    item: ReclaimItem,
    thing: Thing,
}

fn number_items(report: &Report) -> Vec<Numbered> {
    let mut out = Vec::new();
    let mut n = 1;
    for t in &report.things {
        for i in t.items.iter().filter(|i| i.tier < Tier::Guide) {
            out.push(Numbered {
                number: n,
                item: i.clone(),
                thing: t.clone(),
            });
            n += 1;
        }
    }
    out
}

pub fn report_json(report: &Report) -> serde_json::Value {
    // Dates as ISO 8601, sorted keys, the way the Swift CLI printed them.
    let mut v = serde_json::to_value(report).unwrap_or(serde_json::Value::Null);
    if let Some(o) = v.as_object_mut() {
        if let Some(t) = o.get("createdAt").and_then(serde_json::Value::as_f64) {
            o.insert("createdAt".into(), serde_json::Value::String(iso8601(t)));
        }
        for t in o
            .get_mut("things")
            .and_then(serde_json::Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            fix_dates(t);
        }
    }
    v
}

fn fix_dates(t: &mut serde_json::Value) {
    let Some(o) = t.as_object_mut() else { return };
    if let Some(d) = o.get("lastActive").and_then(serde_json::Value::as_f64) {
        o.insert("lastActive".into(), serde_json::Value::String(iso8601(d)));
    }
}

fn iso8601(t: f64) -> String {
    // SAFETY: gmtime_r fills a caller-owned struct.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::gmtime_r(&(t as libc::time_t), &mut tm);
        tm
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec
    )
}

fn shell_quote(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || "/._-".contains(c)) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn print_report(report: &Report, verbose: bool, disk: Option<&ExternalVolume>) {
    let used = report.volume_total.saturating_sub(report.volume_free);
    println!(
        "{}",
        l(
            &format!(
                "磁盘 {} · 已用 {} · 可用 {}",
                bytes(report.volume_total),
                bytes(used),
                bytes(report.volume_free)
            ),
            &format!(
                "Disk {} · used {} · free {}",
                bytes(report.volume_total),
                bytes(used),
                bytes(report.volume_free)
            ),
        )
    );
    let plan = Planner::plan(&report.things, None);
    println!(
        "{}",
        l(
            &format!(
                "预选可腾出 ≈ {}（{} 项，按共享数据实算）",
                bytes(plan.freed),
                plan.items.len()
            ),
            &format!(
                "Preselected to free ≈ {} ({} items, shared data accounted)",
                bytes(plan.freed),
                plan.items.len()
            ),
        )
    );
    println!();
    let numbered = number_items(report);
    let number_of: HashMap<String, i64> = numbered
        .iter()
        .map(|n| (format!("{}|{}", n.item.id, n.thing.id), n.number))
        .collect();
    for kind in ThingKind::ALL {
        let things: Vec<&Thing> = report.things.iter().filter(|t| t.kind == kind).collect();
        if things.is_empty() {
            continue;
        }
        let total: u64 = things.iter().map(|t| t.reclaimable()).sum();
        let head = if total > 0 {
            l(
                &format!("  可腾出 {}", bytes(total)),
                &format!("  reclaimable {}", bytes(total)),
            )
        } else {
            String::new()
        };
        println!("━━ {}{head}", kind.title());
        let limit = if kind == ThingKind::Project { 15 } else { 10 };
        let shown: Vec<&Thing> = if verbose {
            things.clone()
        } else {
            things.iter().take(limit).copied().collect()
        };
        for t in &shown {
            let mut head = format!("  {}  {}", t.title, bytes(t.bytes));
            if let Some(d) = t.last_active {
                head += &format!(
                    "  · {}",
                    l(
                        &format!("活跃于 {}", f::ago(Some(d), now())),
                        &format!("active {}", f::ago(Some(d), now()))
                    )
                );
                if let Some(s) = &t.activity_source {
                    head += &format!("（{s}）");
                }
            }
            if let Some(p) = &t.path {
                head += &format!("  {}", tilde(p));
            }
            println!("{head}");
            if let Some(d) = &t.detail {
                println!("     {d}");
            }
            let items: Vec<&ReclaimItem> = if verbose {
                t.items.iter().collect()
            } else {
                t.items.iter().take(6).collect()
            };
            for i in &items {
                let num = number_of
                    .get(&format!("{}|{}", i.id, t.id))
                    .map_or(String::from("   "), |n| format!("{n:3}"));
                let box_ = if i.tier == Tier::Guide {
                    "   "
                } else if i.preselected {
                    "[x]"
                } else {
                    "[ ]"
                };
                let mut line = format!(
                    "    {num} {box_} {} {}  {}",
                    mark(i.tier),
                    i.label,
                    amount(i)
                );
                if i.estimate != i.bytes && i.tier != Tier::Guide && i.records.is_none() {
                    line += &l(
                        &format!("（占用 {}）", bytes(i.bytes)),
                        &format!(" (occupies {})", bytes(i.bytes)),
                    );
                }
                if let Some(p) = &i.path
                    && i.label != t.title
                    && t.path.as_deref() != Some(p.as_str())
                {
                    line += &format!("  {}", tilde(p));
                }
                println!("{line}");
                if verbose || i.tier != Tier::Guide {
                    let restore = i
                        .restore
                        .as_ref()
                        .map(|r| format!("{}{r}", l("  · 恢复：", "  · restore: ")))
                        .unwrap_or_default();
                    println!("          {}{restore}", i.reason);
                }
                for w in &i.warnings {
                    println!("          ⚠ {w}");
                }
            }
            if t.items.len() > items.len() {
                println!(
                    "{}",
                    l(
                        &format!(
                            "        … 还有 {} 项（-v 查看全部）",
                            t.items.len() - items.len()
                        ),
                        &format!("        … {} more (-v)", t.items.len() - items.len())
                    )
                );
            }
        }
        if things.len() > shown.len() {
            println!(
                "{}",
                l(
                    &format!("  … 还有 {} 个（-v 查看全部）", things.len() - shown.len()),
                    &format!("  … {} more (-v)", things.len() - shown.len())
                )
            );
        }
        println!();
    }
    println!(
        "{}",
        l(
            "● 可再生，直接删除并记录恢复方法   ○ 你的文件，移到废纸篓   ✕ 永久清除的记录   [x] 预选",
            "● regenerable, deleted with a restore note   ○ yours, moved to the Trash   ✕ records erased for good   [x] preselected",
        )
    );
    let mut reclaim = "broom reclaim".to_string();
    if let Some(d) = disk {
        reclaim += &format!(" {}", shell_quote(&d.path));
    }
    println!(
        "{}",
        l(
            &format!("下一步：{reclaim}（先预演）· {reclaim} --add 12 --remove 3 · 确认后加 --yes"),
            &format!(
                "Next: {reclaim} (dry run) · {reclaim} --add 12 --remove 3 · add --yes to run"
            )
        )
    );
    if disk.is_none() {
        for v in volume::external_volumes() {
            println!(
                "{}",
                l(
                    &format!("外接磁盘 {}：broom things {}", v.name, shell_quote(&v.path)),
                    &format!(
                        "External disk {}: broom things {}",
                        v.name,
                        shell_quote(&v.path)
                    )
                )
            );
        }
    }
}

/// The external disk named by the first argument (its mount point), if any.
fn external_disk(args: &Args) -> Option<ExternalVolume> {
    let p = args.positional.first()?;
    let path = paths::standardize(&expand(p));
    match volume::external_volumes()
        .into_iter()
        .find(|v| v.path == path)
    {
        Some(v) => Some(v),
        None => {
            err(&l(
                &format!("{p} 不是已挂载的外接磁盘"),
                &format!("{p} is not a mounted external disk"),
            ));
            std::process::exit(2);
        }
    }
}

/// Scans an external disk (or reuses its index from the last hour) and recognizes what is on it.
fn external_report(v: &ExternalVolume, rescan: bool, args: &Args) -> Option<Report> {
    let url = store::index_path(&v.uuid);
    let mut tree: Option<ScanTree> = None;
    if !rescan && let Some(t) = rs::load_index(&url) {
        let age = now() - t.stats().created_at;
        if age < 3600.0 {
            err(&l(
                &format!(
                    "使用 {} 分钟前的索引（--rescan 重新扫描）",
                    (age / 60.0) as i64
                ),
                &format!(
                    "Using the index from {} min ago (--rescan to refresh)",
                    (age / 60.0) as i64
                ),
            ));
            tree = Some(t);
        }
    }
    if tree.is_none() {
        tree = scan_with_progress(std::slice::from_ref(&v.path), 0);
        if let Some(t) = &tree {
            let _ = rs::save_index(t, &url);
        }
    }
    let tree = tree?;
    let days = args.number("days").unwrap_or(30);
    let report = recognize_external(&tree, v, days, &|m: &str| err(m));
    rs::save(&report, &rs::report_path_for(&v.uuid));
    Some(report)
}

fn make_report(rescan: bool, args: &Args) -> Option<Report> {
    let tree = load_tree(3600.0, rescan)?;
    let days = args.number("days").unwrap_or(30);
    let report = recognize_all(&tree, days, &privacy::roots_to_skip(), &|m: &str| err(m));
    rs::save(&report, &rs::report_path());
    rs::write_history(&report);
    Some(report)
}

fn current_report(args: &Args) -> Option<Report> {
    if !args.has("rescan")
        && let Some(r) = rs::load(&rs::report_path())
        && now() - r.created_at < 3600.0
    {
        return Some(r);
    }
    make_report(args.has("rescan"), args)
}

/// Ctrl-C during a run: the first one stops it at the next step, so the item being done is
/// reported and journaled instead of the process dying mid-item; a second one quits at once.
static STOP: std::sync::LazyLock<Arc<AtomicBool>> =
    std::sync::LazyLock::new(|| Arc::new(AtomicBool::new(false)));

extern "C" fn on_interrupt(_: libc::c_int) {
    if STOP.swap(true, Ordering::SeqCst) {
        std::process::exit(130);
    }
    err(&l(
        "正在停止…（再按一次 Ctrl-C 立刻退出）",
        "Stopping… (Ctrl-C again quits at once)",
    ));
}

fn stop_on_interrupt() {
    // SAFETY: installing a signal handler.
    unsafe {
        libc::signal(
            libc::SIGINT,
            on_interrupt as *const () as libc::sighandler_t,
        );
    }
}

fn run_plan(items: &[ReclaimItem], execute: bool, disk: Option<&ExternalVolume>) {
    let total: u64 = items.iter().map(|i| i.estimate).sum();
    println!(
        "{}",
        l(
            &format!("计划腾出 ≈ {}，共 {} 项：", bytes(total), items.len()),
            &format!("Plan frees ≈ {} in {} items:", bytes(total), items.len())
        )
    );
    for i in items {
        let how = match &i.action {
            ReclaimAction::Delete { .. } | ReclaimAction::DeleteAll { .. } => l("删除", "delete"),
            ReclaimAction::Trash { .. } => l("废纸篓", "trash"),
            ReclaimAction::Command { argv, .. } => format!("$ {}", argv.join(" ")),
            ReclaimAction::Compound { .. } if i.action.is_trash_only() => l(
                &format!("移到废纸篓（{} 处）", i.action.paths().len()),
                &format!("trash ({} places)", i.action.paths().len()),
            ),
            ReclaimAction::Erase { .. } => l("永久清除", "erase"),
            ReclaimAction::Compound { .. } if i.tier == Tier::Erase => l("永久清除", "erase"),
            ReclaimAction::Compound { .. } => l("组合", "combined"),
            ReclaimAction::None => "-".to_string(),
        };
        println!(
            "  {} {}  {}  [{how}]{}",
            mark(i.tier),
            i.label,
            amount(i),
            i.path
                .as_ref()
                .map(|p| format!("  {}", tilde(p)))
                .unwrap_or_default()
        );
    }
    if !execute {
        println!();
        println!(
            "{}",
            l(
                "这是预演，什么都没删。确认无误后加 --yes 执行。",
                "Dry run: nothing was deleted. Add --yes to run it."
            )
        );
        return;
    }
    println!();
    let store = Store::open_default().ok();
    stop_on_interrupt();
    let mount = disk
        .map(|d| d.path.as_str())
        .unwrap_or(firmlinks::DATA_ROOT);
    let before = VolumeInfo::free_bytes(mount);
    let mut done = 0;
    let stop = Arc::clone(&STOP);
    let outcomes = Executor::new(store.as_ref(), |_: &str| {})
        .is_cancelled(move || stop.load(Ordering::SeqCst))
        .run(items);
    for o in &outcomes {
        match o.status {
            Status::Done => {
                done += 1;
                println!(
                    "  ✓ {}  {}",
                    o.item.label,
                    l(
                        &format!("实际腾出 {}", bytes(o.freed.max(0) as u64)),
                        &format!("freed {}", bytes(o.freed.max(0) as u64))
                    )
                );
            }
            Status::Skipped => println!(
                "  – {}  {}{}",
                o.item.label,
                l("跳过：", "skipped: "),
                o.message
            ),
            Status::Failed => println!(
                "  ✗ {}  {}{}",
                o.item.label,
                l("失败：", "failed: "),
                o.message
            ),
            Status::Stopped => println!("  ■ {}  {}", o.item.label, o.message),
        }
    }
    if outcomes.len() < items.len() {
        println!(
            "  ■ {}",
            l(
                &format!("已停止，剩下 {} 项没运行", items.len() - outcomes.len()),
                &format!(
                    "stopped; {} items were not run",
                    items.len() - outcomes.len()
                )
            )
        );
    }
    let after = VolumeInfo::free_bytes(mount);
    println!();
    println!(
        "{}",
        l(
            &format!(
                "完成 {done}/{} 项，可用空间 {} → {}（+{}）",
                items.len(),
                bytes(before),
                bytes(after),
                bytes(after.saturating_sub(before))
            ),
            &format!(
                "Done {done}/{}. Free space {} → {} (+{})",
                items.len(),
                bytes(before),
                bytes(after),
                bytes(after.saturating_sub(before))
            ),
        )
    );
    rs::invalidate(); // the index catches up from FSEvents next time
}

fn usage() {
    println!(
        "
    broom — Broom

      broom things [--rescan] [-v] [--json] [--days 30]   {}
      broom reclaim [--add 3,5] [--remove 2] [--yes]      {}
      broom things /Volumes/<disk>                        {}
      broom reclaim /Volumes/<disk> [--yes]               {}
      broom hibernate <project> [--yes]                   {}
      broom apps                                          {}
      broom sessions [--agent <id>] [--orphans] [--json]  {}
      broom uninstall <app> [--keep-app] [--yes]          {}
      broom wake <project>                                {}
      broom scan [paths…]                                 {}
      broom top [path] [-n 25]                            {}
      broom journal                                       {}
      broom bench [path]                                  {}
    ",
        l(
            "看看空间被谁占了、能腾出多少",
            "what uses space and what can go"
        ),
        l(
            "按预选清理（默认只预演）",
            "reclaim the preselection (dry run by default)"
        ),
        l(
            "外接磁盘上的项目和渲染帧",
            "projects and render frames on an external disk"
        ),
        l(
            "清理外接磁盘上的预选项",
            "reclaim the preselection on an external disk"
        ),
        l("让一个项目休眠", "hibernate one project"),
        l("已安装的应用和它们的数据", "installed apps and their data"),
        l(
            "归纳本地 AI Agent 会话、孤儿会话与附属缓存",
            "organize local AI Agent sessions, orphans & companion bloat"
        ),
        l(
            "卸载应用（或只清它的缓存）",
            "uninstall an app (or clear only its caches)"
        ),
        l("显示恢复命令", "show restore commands"),
        l("全盘扫描并保存索引", "full scan, saves the index"),
        l("某个目录下最大的东西", "biggest items under a path"),
        l("清理记录", "what was done"),
        l("扫描速度测试", "scanner benchmark"),
    );
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let command = argv.first().cloned().unwrap_or_else(|| "help".to_string());
    let args = Args::parse(&argv[argv.len().min(1)..]);
    let volume = VolumeInfo::of(firmlinks::DATA_ROOT);

    match command.as_str() {
        "scan" => {
            let roots: Vec<String> = if args.positional.is_empty() {
                vec![firmlinks::DATA_ROOT.to_string()]
            } else {
                args.positional.iter().map(|p| expand(p)).collect()
            };
            let tree = if args.positional.is_empty() {
                full_scan()
            } else {
                scan_with_progress(&roots, args.number("threads").unwrap_or(0).max(0) as usize)
            };
            let Some(tree) = tree else {
                std::process::exit(1)
            };
            let s = tree.stats();
            println!(
                "{}",
                l(
                    &format!(
                        "合计 {}（克隆和硬链接只算一次；其中共享数据 {}）",
                        bytes(tree.unique_total()),
                        bytes(s.shared_unique)
                    ),
                    &format!(
                        "Total {} (clones and hard links counted once; {} shared)",
                        bytes(tree.unique_total()),
                        bytes(s.shared_unique)
                    ),
                )
            );
            println!(
                "{}",
                l(
                    &format!(
                        "{} 个文件 · {} 个目录 · {:.1} 秒 · {} 线程 · {} 个目录无权限",
                        fmt_count(s.files),
                        fmt_count(s.dirs),
                        s.scan_seconds,
                        s.threads,
                        s.denied_dirs
                    ),
                    &format!(
                        "{} files · {} folders · {:.1}s · {} threads · {} unreadable",
                        fmt_count(s.files),
                        fmt_count(s.dirs),
                        s.scan_seconds,
                        s.threads,
                        s.denied_dirs
                    ),
                )
            );
            if args.positional.is_empty() {
                let hidden = volume.data_used.saturating_sub(tree.unique_total());
                println!(
                    "{}",
                    l(
                        &format!(
                            "数据卷已用 {}，扫描不到 {}（快照、无权限目录）；系统卷和虚拟内存另占 {}",
                            bytes(volume.data_used),
                            bytes(hidden),
                            bytes(volume.other_volumes())
                        ),
                        &format!(
                            "Data volume used {}; {} not visible (snapshots, unreadable); system & VM volumes use {}",
                            bytes(volume.data_used),
                            bytes(hidden),
                            bytes(volume.other_volumes())
                        ),
                    )
                );
            }
        }

        "top" => {
            let Some(tree) = load_tree(f64::INFINITY, false) else {
                std::process::exit(1)
            };
            let target = args
                .positional
                .first()
                .map(|p| expand(p))
                .unwrap_or_else(paths::home_dir);
            let Some(node) = tree.find(&target) else {
                err(&l(
                    &format!("索引里没有这个路径：{target}"),
                    &format!("Not in the index: {target}"),
                ));
                std::process::exit(1);
            };
            let n = args.number("n").unwrap_or(25).max(0) as usize;
            println!("{}  {}", tilde(&tree.path(node)), bytes(tree.size(node)));
            for c in tree.sorted_children(node).into_iter().take(n) {
                print_child(&tree, c);
            }
        }

        "things" => {
            let disk = external_disk(&args);
            let made = match &disk {
                Some(d) => external_report(d, args.has("rescan"), &args),
                None => make_report(args.has("rescan"), &args),
            };
            let Some(report) = made else {
                std::process::exit(1)
            };
            if args.has("json") {
                println!("{}", pretty_sorted(&report_json(&report)));
            } else {
                print_report(&report, args.has("v"), disk.as_ref());
            }
        }

        "reclaim" => {
            let disk = external_disk(&args);
            let current = match &disk {
                Some(d) => {
                    let saved = if args.has("rescan") {
                        None
                    } else {
                        rs::load(&rs::report_path_for(&d.uuid))
                    };
                    match saved.filter(|r| now() - r.created_at < 3600.0) {
                        Some(r) => Some(r),
                        None => external_report(d, args.has("rescan"), &args),
                    }
                }
                None => current_report(&args),
            };
            let Some(report) = current else {
                std::process::exit(1)
            };
            let numbered = number_items(&report);
            let mut selected: HashSet<String> = match args.value("select") {
                Some(sel) => {
                    let nums: HashSet<i64> =
                        sel.split(',').filter_map(|s| s.parse().ok()).collect();
                    numbered
                        .iter()
                        .filter(|x| nums.contains(&x.number))
                        .map(|x| x.item.id.clone())
                        .collect()
                }
                None => numbered
                    .iter()
                    .filter(|x| x.item.preselected)
                    .map(|x| x.item.id.clone())
                    .collect(),
            };
            for n in args.ints("add") {
                if let Some(x) = numbered.iter().find(|x| x.number == n) {
                    selected.insert(x.item.id.clone());
                }
            }
            for n in args.ints("remove") {
                if let Some(x) = numbered.iter().find(|x| x.number == n) {
                    selected.remove(&x.item.id);
                }
            }
            let Plan { items, .. } = Planner::plan(&report.things, Some(&selected));
            run_plan(&items, args.has("yes"), disk.as_ref());
        }

        "hibernate" => {
            let Some(target) = args
                .positional
                .first()
                .map(|p| paths::standardize(&expand(p)))
            else {
                err("broom hibernate <project>");
                std::process::exit(2);
            };
            let Some(report) = current_report(&args) else {
                std::process::exit(1)
            };
            let Some(project) = report.things.iter().find(|t| {
                t.kind == ThingKind::Project && t.path.as_deref() == Some(target.as_str())
            }) else {
                err(&l(
                    &format!("没找到这个项目，或者它没有可再生的产物：{target}"),
                    &format!("No project with rebuildable artifacts at {target}"),
                ));
                std::process::exit(1);
            };
            let items: Vec<ReclaimItem> = project
                .items
                .iter()
                .filter(|i| i.tier == Tier::Regenerable)
                .cloned()
                .collect();
            println!(
                "{}",
                l(
                    &format!(
                        "休眠 {}：删除可再生的产物，源码和 git 不动。",
                        project.title
                    ),
                    &format!(
                        "Hibernating {}: rebuildable artifacts only; source and git stay.",
                        project.title
                    )
                )
            );
            run_plan(&items, args.has("yes"), None);
        }

        "wake" => {
            let Some(target) = args
                .positional
                .first()
                .map(|p| paths::standardize(&expand(p)))
            else {
                err("broom wake <project>");
                std::process::exit(2);
            };
            let store = Store::open_default().unwrap_or_else(|e| {
                err(&e.to_string());
                std::process::exit(1);
            });
            let rows = store
                .query("SELECT path, restore, ts FROM journal WHERE status='done' AND path LIKE ? ORDER BY ts", &[Value::Text(Some(format!("{target}%")))])
                .unwrap_or_default();
            if rows.is_empty() {
                println!(
                    "{}",
                    l(
                        "日志里没有这个项目的休眠记录。",
                        "No hibernation records for this project."
                    )
                );
            }
            let mut seen: HashSet<String> = HashSet::new();
            for r in rows {
                let Some(p) = r[0].text() else { continue };
                let dir = paths::deleting_last(p);
                let restore = r[1].text().unwrap_or("-");
                if seen.insert(format!("{dir}{restore}")) {
                    println!("cd {} && {restore}", tilde(&dir));
                }
            }
        }

        "apps" => {
            let Some(report) = current_report(&args) else {
                std::process::exit(1)
            };
            let mut apps: Vec<&Thing> = report
                .things
                .iter()
                .filter(|t| t.kind == ThingKind::App)
                .collect();
            apps.sort_by_key(|a| std::cmp::Reverse(a.bytes));
            if args.has("json") {
                let mut v = serde_json::to_value(&apps).unwrap_or(serde_json::Value::Null);
                if let Some(list) = v.as_array_mut() {
                    for t in list {
                        fix_dates(t);
                    }
                }
                println!("{}", pretty_sorted(&v));
                return;
            }
            let total: u64 = apps.iter().map(|t| t.bytes).sum();
            println!(
                "{}",
                l(
                    &format!("{} 个应用，连同数据共 {}", apps.len(), bytes(total)),
                    &format!("{} apps, {} with their data", apps.len(), bytes(total))
                )
            );
            for t in apps {
                let caches = t
                    .items
                    .iter()
                    .find(|i| i.tier == Tier::Regenerable)
                    .map(|i| {
                        l(
                            &format!("  缓存 {}", bytes(i.estimate)),
                            &format!("  caches {}", bytes(i.estimate)),
                        )
                    })
                    .unwrap_or_default();
                let opened = t
                    .last_active
                    .map(|d| {
                        l(
                            &format!("  打开于 {}", f::ago(Some(d), now())),
                            &format!("  opened {}", f::ago(Some(d), now())),
                        )
                    })
                    .unwrap_or_default();
                let size = bytes(t.bytes);
                let pad = " ".repeat(9usize.saturating_sub(size.chars().count()));
                println!(
                    "  {pad}{size}  {}{caches}{opened}  {}",
                    t.title,
                    tilde(t.path.as_deref().unwrap_or(""))
                );
            }
            println!(
                "{}",
                l(
                    "卸载：broom uninstall <应用>（先预演，确认后加 --yes）· 只清缓存：加 --keep-app",
                    "Uninstall: broom uninstall <app> (dry run; add --yes to run) · caches only: add --keep-app",
                )
            );
        }

        "uninstall" => {
            let Some(name) = args.positional.first() else {
                err("broom uninstall <app> [--keep-app] [--yes]");
                std::process::exit(2);
            };
            let Some(report) = current_report(&args) else {
                std::process::exit(1)
            };
            let apps: Vec<&Thing> = report
                .things
                .iter()
                .filter(|t| t.kind == ThingKind::App)
                .collect();
            let path = paths::standardize(&expand(name));
            let key = name.to_lowercase().replace(".app", "");
            let hits: Vec<&Thing> = apps
                .into_iter()
                .filter(|t| {
                    t.path.as_deref() == Some(path.as_str())
                        || t.title.to_lowercase() == key
                        || paths::last_component(t.path.as_deref().unwrap_or(""))
                            .to_lowercase()
                            .replace(".app", "")
                            == key
                })
                .collect();
            if hits.len() != 1 {
                if hits.is_empty() {
                    err(&l(
                        &format!("没找到这个应用：{name}。broom apps 列出所有应用"),
                        &format!("No installed app called {name}. broom apps lists them all"),
                    ));
                } else {
                    err(&l(
                        "有几个同名的，用路径指定：",
                        "Several match; give the path:",
                    ));
                    for t in hits {
                        err(&format!("  {}", t.path.as_deref().unwrap_or(&t.title)));
                    }
                }
                std::process::exit(1);
            }
            let app = hits[0];
            let keep = args.has("keep-app");
            let want = if keep { Tier::Regenerable } else { Tier::Yours };
            let items: Vec<ReclaimItem> = app
                .items
                .iter()
                .filter(|i| i.tier == want)
                .cloned()
                .collect();
            if items.is_empty() {
                println!(
                    "{}",
                    l(
                        &format!("{} 没有可以清的缓存。", app.title),
                        &format!("{} has no caches to clear.", app.title)
                    )
                );
                return;
            }
            println!(
                "{}",
                if keep {
                    l(
                        &format!("清理 {} 的缓存：应用和你的数据都留着。", app.title),
                        &format!(
                            "Clearing {}'s caches; the app and your data stay.",
                            app.title
                        ),
                    )
                } else {
                    l(
                        &format!(
                            "卸载 {}：应用和它在资源库里的数据移到废纸篓，可以放回；清倒废纸篓后才腾出空间。",
                            app.title
                        ),
                        &format!(
                            "Uninstalling {}: the app and its data in your Library go to the Trash, where you can put them back. The space comes back when you empty the Trash.",
                            app.title
                        ),
                    )
                }
            );
            for w in items.iter().flat_map(|i| i.warnings.iter()) {
                println!("  ⚠ {w}");
            }
            if !keep
                && let Some(ReclaimAction::Compound { actions }) = items.first().map(|i| &i.action)
            {
                for a in actions.iter().skip(1) {
                    if let ReclaimAction::Trash { path } = a {
                        println!("    {}", tilde(path));
                    }
                }
            }
            run_plan(&items, args.has("yes"), None);
        }

        "journal" => {
            let store = Store::open_default().unwrap_or_else(|e| {
                err(&e.to_string());
                std::process::exit(1);
            });
            let rows = store
                .query("SELECT ts, status, action, item_id, estimated, free_before, free_after, restore, detail FROM journal ORDER BY ts DESC LIMIT 50", &[])
                .unwrap_or_default();
            for r in rows {
                let freed = (r[6].int() - r[5].int()).max(0) as u64;
                println!(
                    "{}  {}  {}  {}  {}",
                    stamp_short(r[0].real()),
                    r[1].text().unwrap_or(""),
                    r[2].text().unwrap_or(""),
                    bytes(freed),
                    tilde(r[3].text().unwrap_or(""))
                );
                // Why an item didn't go, and why the helper passed an app on to Finder. A finished
                // item's other details (what a venv contained) are long and stay in the database.
                let lines: Vec<&str> = r[8].text().unwrap_or("").lines().collect();
                let shown: Vec<&str> = if r[1].text() == Some("done") {
                    lines
                        .into_iter()
                        .filter(|l| l.starts_with("helper:"))
                        .collect()
                } else {
                    lines.into_iter().take(4).collect()
                };
                for line in shown {
                    println!("             {}", tilde(line));
                }
            }
        }

        "bench" => {
            let root = args
                .positional
                .first()
                .map(|p| expand(p))
                .unwrap_or_else(|| paths::append(&paths::home_dir(), "workspace"));
            for t in [4usize, 8, 16, 32] {
                let o = ScanOptions {
                    threads: t,
                    ..ScanOptions::default()
                };
                let Some(tree) = ScanTree::scan(std::slice::from_ref(&root), None, &o, None, None)
                else {
                    continue;
                };
                let s = tree.stats();
                println!(
                    "threads={t:2}  {:.2}s  {} files  {:.0} files/s  total {}",
                    s.scan_seconds,
                    fmt_count(s.files),
                    s.files as f64 / s.scan_seconds,
                    bytes(tree.unique_total())
                );
            }
        }

        "sessions" => {
            let agent_filter = match args.value("agent") {
                Some(raw) => match AgentKind::from_filter(raw) {
                    Some(k) => Some(k),
                    None => {
                        let valid: Vec<&str> = AgentKind::ALL.iter().map(|a| a.id()).collect();
                        err(&l(
                            &format!("未知的 Agent：{raw}。可选：{}", valid.join(", ")),
                            &format!("Unknown agent: {raw}. Valid: {}", valid.join(", ")),
                        ));
                        std::process::exit(2);
                    }
                },
                None => None,
            };
            let only_orphans = args.has("orphans");
            let only_companion = args.has("companion");
            let min_days = args.number("days").filter(|d| *d > 0).map(|d| d as u64);
            let now_ts = now();
            let report = agent_sessions::scan(None);
            let filtered: Vec<&agent_sessions::AgentSessionEntry> = report
                .entries
                .iter()
                .filter(|e| {
                    if let Some(a) = agent_filter
                        && e.agent != a
                    {
                        return false;
                    }
                    if only_orphans && !e.is_orphan() {
                        return false;
                    }
                    if only_companion
                        && e.entry_kind != SessionEntryKind::Companion
                        && e.slim_item.is_none()
                    {
                        return false;
                    }
                    if let Some(days) = min_days
                        && !e.is_older_than_days(now_ts, days)
                    {
                        return false;
                    }
                    true
                })
                .collect();

            if args.has("json") {
                let v = serde_json::to_value(&filtered).unwrap_or(serde_json::Value::Null);
                println!("{}", pretty_sorted(&v));
                return;
            }

            let total: u64 = filtered.iter().map(|e| e.bytes).sum();
            let orphans = filtered.iter().filter(|e| e.is_orphan()).count();
            let active = filtered.iter().filter(|e| e.is_active).count();
            println!(
                "{}",
                l(
                    &format!(
                        "{} 条 AI 会话/附属记录，共 {}（孤儿 {} 条 · 活跃受保护 {} 条）",
                        filtered.len(),
                        bytes(total),
                        orphans,
                        active
                    ),
                    &format!(
                        "{} AI session/companion entries, {} total ({} orphans · {} active protected)",
                        filtered.len(),
                        bytes(total),
                        orphans,
                        active
                    )
                )
            );
            let limit = args.number("n").map(|n| n.max(1) as usize).unwrap_or(50);
            for e in filtered.iter().take(limit) {
                let size = bytes(e.bytes);
                let pad = " ".repeat(9usize.saturating_sub(size.chars().count()));
                let mut tags = Vec::new();
                if e.is_active {
                    tags.push(l("活跃", "active"));
                }
                if e.is_orphan() {
                    tags.push(l("孤儿", "orphan"));
                }
                if e.entry_kind == SessionEntryKind::Companion {
                    tags.push(l("附属", "companion"));
                } else if e.companion_bytes > 0 {
                    tags.push(l(
                        &format!("附件 {}", bytes(e.companion_bytes)),
                        &format!("uploads {}", bytes(e.companion_bytes)),
                    ));
                }
                let tag_str = if tags.is_empty() {
                    String::new()
                } else {
                    format!("  [{}]", tags.join(", "))
                };
                let proj = e
                    .project_path
                    .as_deref()
                    .map(|p| format!("  {}", tilde(p)))
                    .unwrap_or_default();
                let when = if e.modified > 0.0 {
                    format!("  {}", f::ago(Some(e.modified), now_ts))
                } else {
                    String::new()
                };
                println!(
                    "  {pad}{size}  [{:<11}] {}{tag_str}{when}{proj}",
                    e.agent.title(),
                    e.title
                );
            }
            if filtered.len() > limit {
                println!(
                    "  {}",
                    l(
                        &format!(
                            "…其余 {} 条未展开，可加 -n {} 查看",
                            filtered.len() - limit,
                            filtered.len()
                        ),
                        &format!(
                            "…{} more omitted; pass -n {} to show all",
                            filtered.len() - limit,
                            filtered.len()
                        )
                    )
                );
            }
        }

        _ => usage(),
    }
}

fn stamp_short(t: f64) -> String {
    let p = f::parts(t);
    format!("{:02}-{:02} {:02}:{:02}", p.month, p.day, p.hour, p.minute)
}

fn print_child(tree: &ScanTree, c: NodeID) {
    let x = tree.node(c);
    let mut tags: Vec<String> = Vec::new();
    if x.flags() & fastscan::F_COLLAPSED != 0 {
        tags.push(l("整体", "folded"));
    }
    if x.flags() & fastscan::F_MOUNTPOINT != 0 {
        tags.push(l("其他卷", "other volume"));
    }
    if x.flags() & fastscan::F_DENIED != 0 {
        tags.push(l("无权限", "unreadable"));
    }
    if x.flags() & fastscan::F_SPARSE != 0 {
        tags.push(l("稀疏", "sparse"));
    }
    if x.t_shared() > 0 {
        tags.push(l(
            &format!("共享 {}", bytes(x.t_shared())),
            &format!("shared {}", bytes(x.t_shared())),
        ));
    }
    let name = format!(
        "{}{}",
        tree.name(c),
        if x.flags() & fastscan::F_DIR != 0 {
            "/"
        } else {
            ""
        }
    );
    let size = bytes(tree.size(c));
    println!(
        "  {}{}  {}{}",
        " ".repeat(10usize.saturating_sub(size.chars().count())),
        size,
        name,
        if tags.is_empty() {
            String::new()
        } else {
            format!("  [{}]", tags.join(", "))
        }
    );
}

/// Pretty JSON with keys in sorted order, as `JSONEncoder` with `.sortedKeys` prints it.
fn pretty_sorted(v: &serde_json::Value) -> String {
    let mut sorted = serde_json::Value::Null;
    sort_into(v, &mut sorted);
    serde_json::to_string_pretty(&sorted).unwrap_or_default()
}

fn sort_into(src: &serde_json::Value, dst: &mut serde_json::Value) {
    match src {
        serde_json::Value::Object(o) => {
            let mut keys: Vec<&String> = o.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for k in keys {
                let mut v = serde_json::Value::Null;
                sort_into(&o[k], &mut v);
                out.insert(k.clone(), v);
            }
            *dst = serde_json::Value::Object(out);
        }
        serde_json::Value::Array(a) => {
            let out = a
                .iter()
                .map(|x| {
                    let mut v = serde_json::Value::Null;
                    sort_into(x, &mut v);
                    v
                })
                .collect();
            *dst = serde_json::Value::Array(out);
        }
        other => *dst = other.clone(),
    }
}
