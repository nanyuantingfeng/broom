//! Ports of `ScannerTests`, `AccountingTests` and `HistoryTests` from the Swift suite.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

use disk_core::fastscan::{self, ScanOptions};
use disk_core::model::ThingKind;
use disk_core::report_store::{self, ThingChange};
use disk_core::shared_accounting::SharedAccounting;
use disk_core::store::{Store, Value};
use disk_core::tree::{Cancellation, NodeID, ScanTree};
use disk_core::{firmlinks, paths};

/// A scratch folder on the data volume (APFS, so clones work). Removed when dropped.
struct Fixture {
    root: String,
}

static FIXTURES: AtomicU32 = AtomicU32::new(0);

impl Fixture {
    fn new(name: &str) -> Fixture {
        let n = FIXTURES.fetch_add(1, Ordering::Relaxed);
        let tmp = std::env::temp_dir().display().to_string();
        let root = format!(
            "{}/smd-tests/{}/{}-{}",
            tmp.trim_end_matches('/'),
            std::process::id(),
            name,
            n
        );
        std::fs::create_dir_all(&root).expect("fixture folder");
        Fixture { root }
    }

    fn path(&self, rel: &str) -> String {
        paths::append(&self.root, rel)
    }

    fn file(&self, rel: &str, mb: usize, text: Option<&str>) -> String {
        let p = self.path(rel);
        std::fs::create_dir_all(paths::deleting_last(&p)).expect("parent");
        match text {
            Some(t) => std::fs::write(&p, t).expect("write"),
            None => {
                // Random bytes on every page, so nothing compresses or shares blocks.
                let len = mb.max(1) << 20;
                let mut bytes = vec![0u8; len];
                let mut x: u64 = 0x9e37_79b9_7f4a_7c15_u64.wrapping_add(len as u64);
                for (i, b) in bytes.iter_mut().enumerate() {
                    if i % 4096 == 0 {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                    }
                    *b = (x >> ((i % 8) * 8)) as u8;
                }
                std::fs::write(&p, bytes).expect("write");
            }
        }
        p
    }

    fn clone(&self, src: &str, dst: &str) {
        let d = self.path(dst);
        std::fs::create_dir_all(paths::deleting_last(&d)).expect("parent");
        let s = std::ffi::CString::new(self.path(src)).expect("cstring");
        let d = std::ffi::CString::new(d).expect("cstring");
        // SAFETY: two valid C strings; clonefile makes an APFS clone.
        assert_eq!(unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0) }, 0);
    }

    fn hardlink(&self, src: &str, dst: &str) {
        let d = self.path(dst);
        std::fs::create_dir_all(paths::deleting_last(&d)).expect("parent");
        // SAFETY: two valid C strings.
        assert_eq!(
            unsafe { libc::link(self.path(src).as_ptr().cast(), d.as_ptr().cast()) },
            0
        );
    }

    fn scan(&self) -> ScanTree {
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
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn scans_can_be_cancelled() {
    let f = Fixture::new("cancel");
    f.file("a/b.bin", 2, None);
    let stop = Cancellation::new();
    assert!(
        ScanTree::scan(
            std::slice::from_ref(&f.root),
            None,
            &ScanOptions::default(),
            Some(&Cancellation::new()),
            None
        )
        .is_some()
    );
    stop.cancel();
    assert!(
        ScanTree::scan(
            std::slice::from_ref(&f.root),
            None,
            &ScanOptions::default(),
            Some(&stop),
            None
        )
        .is_none()
    );
}

#[test]
fn clones_and_hard_links_are_counted_once() {
    let f = Fixture::new("clones");
    f.file("a.bin", 4, None);
    f.clone("a.bin", "b.bin");
    f.clone("a.bin", "c.bin");
    f.hardlink("a.bin", "hl.bin");
    f.file("d.bin", 2, None);
    let t = f.scan();
    let mb = 1 << 20;
    // 4 MiB shared group counted once + 2 MiB unique file.
    assert!(
        t.unique_total() >= 6 * mb && t.unique_total() < 6 * mb + 200_000,
        "{}",
        t.unique_total()
    );
    // Fair shares add up to the same total.
    let root = t.children(ScanTree::ROOT)[0];
    assert!((t.size(root) as i64 - t.unique_total() as i64).abs() < (mb / 2) as i64);
}

#[test]
fn dependency_trees_are_folded_and_markers_found() {
    let f = Fixture::new("fold");
    f.file("app/package.json", 0, Some("{}"));
    f.file("app/pnpm-lock.yaml", 0, Some("lock"));
    for i in 0..30 {
        f.file(
            &format!("app/node_modules/pkg{i}/lib/index.js"),
            0,
            Some("x"),
        );
    }
    f.file("app/node_modules/big/blob.bin", 2, None);
    let t = f.scan();
    let app = t.find(&f.path("app")).expect("app");
    assert!(t.has_marker(app, fastscan::M_PACKAGE_JSON));
    assert!(t.has_marker(app, fastscan::M_LOCK_PNPM));
    let nm = t.find(&f.path("app/node_modules")).expect("node_modules");
    assert!(t.has_flag(nm, fastscan::F_COLLAPSED));
    assert!(t.children(nm).is_empty());
    assert!(t.size(nm) >= 2 << 20);
    assert_eq!(t.node(nm).t_files(), 31);
}

#[test]
fn snapshot_round_trip() {
    let f = Fixture::new("snapshot");
    f.file("x/y/z.bin", 2, None);
    let t = f.scan();
    let url = PathBuf::from(f.path("index.bin"));
    t.save(&url).expect("save");
    let u = ScanTree::load(&url).expect("load");
    assert_eq!(u.count(), t.count());
    assert_eq!(u.unique_total(), t.unique_total());
    assert!(u.find(&f.path("x/y/z.bin")).is_some());
}

#[test]
fn synthetic_tree_from_folder_sizes() {
    let root = "/nonexistent/smd-demo";
    let folders = [
        (format!("{root}/code/app/node_modules"), 300),
        (format!("{root}/code/app"), 50),
        (format!("{root}/Movies"), 1000),
    ]
    .into_iter()
    .collect();
    let folded = [format!("{root}/code/app/node_modules")]
        .into_iter()
        .collect();
    let t = ScanTree::synthetic(root, &folders, &folded, 0.0).expect("synthetic");
    let app = t.find(&format!("{root}/code/app")).expect("app");
    let nm = t
        .find(&format!("{root}/code/app/node_modules"))
        .expect("node_modules");
    assert_eq!(t.size(app), 350);
    assert_eq!(t.size(t.find(root).expect("root")), 1350);
    assert_eq!(t.unique_total(), 1350);
    assert!(t.has_flag(nm, fastscan::F_COLLAPSED));
    assert!(!t.has_flag(app, fastscan::F_COLLAPSED));
    assert_eq!(t.path(nm), format!("{root}/code/app/node_modules"));
    let names: Vec<String> = t
        .sorted_children(t.find(root).expect("root"))
        .iter()
        .map(|&c| t.name(c).to_string())
        .collect();
    assert_eq!(names, ["Movies", "code"]);
}

#[test]
fn firmlink_paths() {
    assert_eq!(
        firmlinks::user_path("/System/Volumes/Data/Users/a/b"),
        "/Users/a/b"
    );
    assert_eq!(
        firmlinks::data_path("/Users/a/b"),
        "/System/Volumes/Data/Users/a/b"
    );
    assert_eq!(
        firmlinks::user_path("/System/Volumes/Data/.Spotlight-V100"),
        "/System/Volumes/Data/.Spotlight-V100"
    );
}

#[test]
fn cache_and_venv_free_together() {
    let f = Fixture::new("acct");
    f.file("cache/archive/w1.so", 3, None);
    f.file("cache/archive/only-cache.so", 1, None);
    f.clone("cache/archive/w1.so", "venv/lib/w1.so");
    f.file("venv/lib/own.py", 1, None);
    let acct = SharedAccounting::new(&[f.path("cache"), f.path("venv")]).expect("accounting");
    let mb: u64 = 1 << 20;
    let cache_only = acct.freed(&HashSet::from([0]));
    assert!(cache_only.total() >= mb && cache_only.total() < 2 * mb); // only the unshared file
    assert!(cache_only.trapped >= 3 * mb);
    let both = acct.freed(&HashSet::from([0, 1]));
    assert!(both.total() >= 5 * mb && both.trapped == 0);
}

fn gb(x: f64) -> u64 {
    (x * 1e9) as u64
}

/// A history like `write_history` leaves: one row per thing per day, with a day missing.
fn history_store(root: &str) -> Store {
    let store =
        Store::new(std::path::Path::new(&paths::append(root, "smd.sqlite"))).expect("store");
    let rows = [
        ("2026-11-01", "project:a", ThingKind::Project, 10.0),
        ("2026-11-01", "cache:b", ThingKind::DevCache, 5.0),
        ("2026-11-01", "model:old", ThingKind::Model, 2.0),
        ("2026-11-03", "project:a", ThingKind::Project, 13.0),
        ("2026-11-03", "cache:b", ThingKind::DevCache, 5.0),
        ("2026-11-03", "cache:gone", ThingKind::DevCache, 4.0),
        ("2026-11-05", "project:a", ThingKind::Project, 12.0),
        ("2026-11-05", "cache:b", ThingKind::DevCache, 5.0),
        ("2026-11-05", "model:new", ThingKind::Model, 1.0),
        ("2026-11-06", "project:later", ThingKind::Project, 9.0),
    ];
    for (day, id, kind, size) in rows {
        store
            .run(
                "INSERT INTO history(day, thing_id, kind, title, bytes, reclaimable) VALUES(?,?,?,?,?,?)",
                &[Value::Text(Some(day.into())), Value::Text(Some(id.into())), Value::Text(Some(kind.as_str().into())), Value::Text(Some(id.into())), Value::Int(gb(size) as i64), Value::Int(0)],
            )
            .expect("insert");
    }
    store
}

#[test]
fn day_is_compared_with_the_last_day_before_it_with_a_record() {
    let f = Fixture::new("history");
    let store = history_store(&f.root);
    let d = detail("2026-11-05", &store);
    assert_eq!(d.previous_day.as_deref(), Some("2026-11-03"));
    // Biggest change first, either way; a tie goes to the bigger thing.
    let ids: Vec<&str> = d.things.iter().map(|t| t.thing_id.as_str()).collect();
    assert_eq!(ids, ["cache:gone", "project:a", "model:new", "cache:b"]);
    let by = |id: &str| d.things.iter().find(|t| t.thing_id == id);
    assert_eq!(
        by("project:a").map(ThingChange::change),
        Some(-(gb(1.0) as i64))
    );
    assert_eq!(by("cache:b").map(ThingChange::change), Some(0));
    assert_eq!(by("model:new").and_then(|t| t.before), None);
    assert_eq!(by("model:new").and_then(|t| t.bytes), Some(gb(1.0)));
    assert_eq!(by("cache:gone").and_then(|t| t.bytes), None);
    assert_eq!(by("cache:gone").and_then(|t| t.before), Some(gb(4.0)));
    assert_eq!(by("cache:gone").map(|t| t.kind.as_str()), Some("devCache"));
    // Only the two days: neither older things nor later ones show up.
    assert!(by("model:old").is_none());
    assert!(by("project:later").is_none());
}

/// `ReportStore.detail(day:in:)`: each thing on `day` next to the last day before it with a record.
fn detail(day: &str, store: &Store) -> report_store::DayDetail {
    let previous = store
        .query(
            "SELECT MAX(day) FROM history WHERE day < ?",
            &[Value::Text(Some(day.into()))],
        )
        .expect("query")
        .first()
        .and_then(|r| r.first())
        .and_then(Value::text)
        .map(String::from);
    let rows = store
        .query(
            "SELECT day, thing_id, kind, title, bytes FROM history WHERE day = ? OR day = ?",
            &[Value::Text(Some(day.into())), Value::Text(previous.clone())],
        )
        .expect("query");
    report_store::detail_from_rows(
        day,
        rows.into_iter()
            .map(|r| report_store::ThingPoint {
                day: r[0].text().unwrap_or("").into(),
                thing_id: r[1].text().unwrap_or("").into(),
                kind: r[2].text().unwrap_or("").into(),
                title: r[3].text().unwrap_or("").into(),
                bytes: r[4].int().max(0) as u64,
            })
            .collect(),
    )
}

#[test]
fn a_day_without_records_is_passed_over() {
    let f = Fixture::new("history2");
    let store = history_store(&f.root);
    let d = detail("2026-11-03", &store);
    assert_eq!(d.previous_day.as_deref(), Some("2026-11-01"));
    let by = |id: &str| d.things.iter().find(|t| t.thing_id == id);
    assert_eq!(
        by("project:a").map(ThingChange::change),
        Some(gb(3.0) as i64)
    );
    assert_eq!(by("model:old").and_then(|t| t.bytes), None);
    assert_eq!(by("cache:gone").and_then(|t| t.before), None);
}

#[test]
fn the_first_day_has_nothing_to_compare_with() {
    let f = Fixture::new("history3");
    let store = history_store(&f.root);
    let d = detail("2026-11-01", &store);
    assert!(d.previous_day.is_none());
    let ids: Vec<&str> = d.things.iter().map(|t| t.thing_id.as_str()).collect();
    assert_eq!(ids, ["project:a", "cache:b", "model:old"]);
    assert!(d.things.iter().all(|t| t.before.is_none()));
}

#[allow(dead_code)]
fn unused(_: NodeID) {}
