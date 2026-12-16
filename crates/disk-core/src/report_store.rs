//! Where the last report lives, shared by the CLI and the app, and the history of sizes.

use std::collections::HashMap;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

use crate::fmt;
use crate::model::Report;
use crate::store::{Store, Value};
use crate::tree::ScanTree;
use crate::volume::VolumeInfo;

pub fn report_path() -> PathBuf {
    crate::store::support_dir().join("last-report.json")
}

pub fn index_path() -> PathBuf {
    crate::store::index_path(&VolumeInfo::of(crate::firmlinks::DATA_ROOT).uuid)
}

/// An external disk's report; its index is `store::index_path(uuid)` like the startup disk's.
pub fn report_path_for(uuid: &str) -> PathBuf {
    crate::store::support_dir().join(format!("report-{uuid}.json"))
}

pub fn save(report: &Report, to: &Path) {
    let _ = crate::store::ensure();
    let tmp_str = format!("{}.tmp", to.display());
    let tmp = Path::new(&tmp_str);
    let ok = std::fs::File::create(tmp).ok().is_some_and(|f| {
        let mut w = BufWriter::with_capacity(64 * 1024, f);
        serde_json::to_writer(&mut w, report).is_ok() && w.flush().is_ok()
    });
    if ok {
        let _ = std::fs::rename(tmp, to);
    } else {
        let _ = std::fs::remove_file(tmp);
    }
}

pub fn load(from: &Path) -> Option<Report> {
    let f = std::fs::File::open(from).ok()?;
    serde_json::from_reader(BufReader::with_capacity(64 * 1024, f)).ok()
}

pub fn load_index(from: &Path) -> Option<ScanTree> {
    ScanTree::load(from).ok()
}

pub fn save_index(tree: &ScanTree, to: &Path) -> std::io::Result<()> {
    crate::store::ensure()?;
    tree.save(to)
}

/// After deleting things the report no longer matches the disk. The index stays: it catches up
/// from FSEvents.
pub fn invalidate() {
    let _ = std::fs::remove_file(report_path());
}

pub fn write_history(r: &Report) {
    let Ok(store) = Store::open_default() else {
        return;
    };
    let day = Store::today(fmt::now());
    // Compute volume info before acquiring the SQLite write lock.
    let v = VolumeInfo::of(crate::firmlinks::DATA_ROOT);
    let _ = store.run("BEGIN IMMEDIATE", &[]);
    for t in &r.things {
        if t.bytes == 0 {
            continue;
        }
        let _ = store.run(
            "INSERT OR REPLACE INTO history(day, thing_id, kind, title, bytes, reclaimable) VALUES(?,?,?,?,?,?)",
            &[Value::Text(Some(day.clone())), Value::Text(Some(t.id.clone())), Value::Text(Some(t.kind.as_str().to_string())), Value::Text(Some(t.title.clone())), Value::Int(t.bytes as i64), Value::Int(t.reclaimable() as i64)],
        );
    }
    let _ = store.run(
        "INSERT OR REPLACE INTO volume_history(day, used, free, scanned) VALUES(?,?,?,?)",
        &[
            Value::Text(Some(day)),
            Value::Int(v.data_used as i64),
            Value::Int(v.free as i64),
            Value::Int(r.scanned as i64),
        ],
    );
    let _ = store.run("COMMIT", &[]);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DayPoint {
    pub day: String,
    pub kind: String,
    pub bytes: u64,
}

impl DayPoint {
    pub fn id(&self) -> String {
        format!("{}{}", self.day, self.kind)
    }
}

/// Bytes per kind per day, plus a "free" series.
pub fn history() -> Vec<DayPoint> {
    let Ok(store) = Store::open_default() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Ok(rows) = store.query(
        "SELECT day, kind, SUM(bytes) FROM history GROUP BY day, kind ORDER BY day",
        &[],
    ) {
        out.extend(rows.into_iter().map(|r| DayPoint {
            day: r[0].text().unwrap_or("").to_string(),
            kind: r[1].text().unwrap_or("").to_string(),
            bytes: r[2].int().max(0) as u64,
        }));
    }
    if let Ok(rows) = store.query("SELECT day, free FROM volume_history ORDER BY day", &[]) {
        out.extend(rows.into_iter().map(|r| DayPoint {
            day: r[0].text().unwrap_or("").to_string(),
            kind: "free".into(),
            bytes: r[1].int().max(0) as u64,
        }));
    }
    out
}

/// One thing's size on one day, as `write_history` recorded it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThingPoint {
    pub day: String,
    pub thing_id: String,
    pub kind: String,
    pub title: String,
    pub bytes: u64,
}

/// A thing on a chosen day next to the last day before it with a record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThingChange {
    pub thing_id: String,
    pub kind: String,
    pub title: String,
    /// On the day; None when it was recorded the day before but not anymore.
    pub bytes: Option<u64>,
    /// On the day before; None when it is new.
    pub before: Option<u64>,
}

impl ThingChange {
    pub fn id(&self) -> &str {
        &self.thing_id
    }

    pub fn change(&self) -> i64 {
        self.bytes.unwrap_or(0) as i64 - self.before.unwrap_or(0) as i64
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DayDetail {
    pub day: String,
    /// The last day before `day` with a record; None on the first one.
    pub previous_day: Option<String>,
    /// By how much they changed, up or down, then by size: what grew and what went come first.
    pub things: Vec<ThingChange>,
}

/// Each thing on `day`, and what changed since the last day before it with a record.
pub fn detail(day: &str) -> DayDetail {
    let Ok(store) = Store::open_default() else {
        return DayDetail {
            day: day.to_string(),
            previous_day: None,
            things: Vec::new(),
        };
    };
    let previous = store
        .query(
            "SELECT MAX(day) FROM history WHERE day < ?",
            &[Value::Text(Some(day.to_string()))],
        )
        .ok()
        .and_then(|rows| {
            rows.first()
                .and_then(|r| r.first())
                .and_then(Value::text)
                .map(String::from)
        });
    let rows = store
        .query(
            "SELECT day, thing_id, kind, title, bytes FROM history WHERE day = ? OR day = ?",
            &[
                Value::Text(Some(day.to_string())),
                Value::Text(previous.clone()),
            ],
        )
        .unwrap_or_default();
    detail_from_rows(
        day,
        rows.into_iter()
            .map(|r| ThingPoint {
                day: r[0].text().unwrap_or("").to_string(),
                thing_id: r[1].text().unwrap_or("").to_string(),
                kind: r[2].text().unwrap_or("").to_string(),
                title: r[3].text().unwrap_or("").to_string(),
                bytes: r[4].int().max(0) as u64,
            })
            .collect(),
    )
}

/// The same from rows of any days; demo mode keeps its made-up history in memory.
pub fn detail_from_rows(day: &str, rows: Vec<ThingPoint>) -> DayDetail {
    let previous = rows
        .iter()
        .map(|r| r.day.as_str())
        .filter(|d| *d < day)
        .max()
        .map(String::from);
    let mut by_id: HashMap<String, ThingChange> = HashMap::new();
    if let Some(prev) = &previous {
        for r in rows.iter().filter(|r| &r.day == prev) {
            by_id.insert(
                r.thing_id.clone(),
                ThingChange {
                    thing_id: r.thing_id.clone(),
                    kind: r.kind.clone(),
                    title: r.title.clone(),
                    bytes: None,
                    before: Some(r.bytes),
                },
            );
        }
    }
    // The day's own title and kind win: a thing can be renamed.
    for r in rows.iter().filter(|r| r.day == day) {
        let before = by_id.get(&r.thing_id).and_then(|c| c.before);
        by_id.insert(
            r.thing_id.clone(),
            ThingChange {
                thing_id: r.thing_id.clone(),
                kind: r.kind.clone(),
                title: r.title.clone(),
                bytes: Some(r.bytes),
                before,
            },
        );
    }
    let mut things: Vec<ThingChange> = by_id.into_values().collect();
    things.sort_by(|a, b| {
        a.change()
            .unsigned_abs()
            .cmp(&b.change().unsigned_abs())
            .reverse()
            .then_with(|| a.bytes.unwrap_or(0).cmp(&b.bytes.unwrap_or(0)).reverse())
            .then_with(|| (&a.title, &a.thing_id).cmp(&(&b.title, &b.thing_id)))
    });
    DayDetail {
        day: day.to_string(),
        previous_day: previous,
        things,
    }
}
