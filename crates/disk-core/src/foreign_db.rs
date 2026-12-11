//! Another program's SQLite database: a browser's history, cookies or form entries.
//!
//! Reading only counts rows; nothing is read out of them. Erasing runs in one exclusive
//! transaction, so the database is either fully erased or left as it was, and fails at once if
//! the program still holds it open.

use std::collections::HashSet;
use std::path::Path;

use crate::fmt::l;

#[derive(Debug)]
pub enum Failure {
    Open(String),
    /// Another program holds a lock on it: the browser is still running.
    Busy,
    Sql(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Open(m) => write!(
                f,
                "{}",
                l(
                    &format!("打不开数据库：{m}"),
                    &format!("can't open the database: {m}")
                )
            ),
            Failure::Busy => write!(
                f,
                "{}",
                l(
                    "数据库正被占用，浏览器可能还开着",
                    "the database is in use; is the browser still open?"
                )
            ),
            Failure::Sql(m) => write!(f, "SQLite: {m}"),
        }
    }
}

/// Opens read-only without taking any lock: Chrome holds its databases locked while it runs, and
/// a count may be slightly stale then, which is fine for showing a number.
fn open_snapshot(path: &str) -> Option<rusqlite::Connection> {
    let enc: String = path
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "/-._~".contains(c) {
                c.to_string()
            } else {
                format!("%{:02X}", c as u32)
            }
        })
        .collect();
    rusqlite::Connection::open_with_flags(
        format!("file:{enc}?immutable=1"),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY
            | rusqlite::OpenFlags::SQLITE_OPEN_URI
            | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
}

fn names(db: &rusqlite::Connection) -> Option<HashSet<String>> {
    let mut st = db
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
        .ok()?;
    let rows = st.query_map([], |r| r.get::<_, String>(0)).ok()?;
    let mut out = HashSet::new();
    for r in rows {
        out.insert(r.ok()?);
    }
    Some(out)
}

/// The database's tables, or None if it can't be read (missing, not SQLite, no access).
pub fn tables(path: &str) -> Option<HashSet<String>> {
    if !Path::new(path).is_file() || !is_readable(path) {
        return None;
    }
    open_snapshot(path).and_then(|db| names(&db))
}

fn is_readable(path: &str) -> bool {
    std::fs::File::open(path).is_ok()
}

/// Rows in `table`, or None if it can't be read.
pub fn count(path: &str, table: &str, condition: Option<&str>) -> Option<usize> {
    if !Path::new(path).is_file() || !is_readable(path) {
        return None;
    }
    let db = open_snapshot(path)?;
    if !names(&db)?.contains(table) {
        return None;
    }
    let sql = format!(
        "SELECT count(*) FROM {}{}",
        quote(table),
        condition.map(|c| format!(" WHERE {c}")).unwrap_or_default()
    );
    db.query_row(&sql, [], |r| r.get::<_, i64>(0))
        .ok()
        .map(|n| n.max(0) as usize)
}

/// `"DELETE FROM \"table\""`.
pub fn delete_all(table: &str) -> String {
    format!("DELETE FROM {}", quote(table))
}

pub fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Runs `statements` in one exclusive transaction and returns the rows they changed. A statement
/// on a table this version of the program doesn't have is skipped; any other error rolls
/// everything back. Deleted rows are overwritten (secure_delete) and the file is compacted
/// afterwards, so the records don't linger in free pages.
pub fn erase(path: &str, statements: &[String]) -> Result<usize, Failure> {
    let db = rusqlite::Connection::open(path).map_err(|e| Failure::Open(e.to_string()))?;
    db.busy_timeout(std::time::Duration::ZERO)
        .map_err(|e| Failure::Sql(e.to_string()))?;
    let exec = |sql: &str| db.execute_batch(sql);
    let _ = exec("PRAGMA secure_delete = ON");
    match exec("BEGIN EXCLUSIVE") {
        Ok(()) => {}
        Err(e) if is_busy(&e) => return Err(Failure::Busy),
        Err(e) => return Err(Failure::Sql(e.to_string())),
    }
    let mut changed = 0;
    for sql in statements {
        let mut st = match db.prepare(sql) {
            Ok(st) => st,
            Err(e) => {
                let m = e.to_string();
                // Another version of the program: a table or column it doesn't have.
                if m.starts_with("no such table") || m.starts_with("no such column") {
                    continue;
                }
                let _ = exec("ROLLBACK");
                return Err(Failure::Sql(m));
            }
        };
        // Step to the end: a statement may return rows (RETURNING) before it is done.
        let run = st.raw_query();
        let mut rows = run;
        let stepped = loop {
            match rows.next() {
                Ok(Some(_)) => continue,
                Ok(None) => break Ok(()),
                Err(e) => break Err(e),
            }
        };
        if let Err(e) = stepped {
            let _ = exec("ROLLBACK");
            return Err(if is_busy(&e) {
                Failure::Busy
            } else {
                Failure::Sql(e.to_string())
            });
        }
        changed += db.changes() as usize;
    }
    if let Err(e) = exec("COMMIT") {
        let _ = exec("ROLLBACK");
        return Err(Failure::Sql(e.to_string()));
    }
    // Compacting is a bonus: the rows are already gone.
    let _ = exec("VACUUM");
    Ok(changed)
}

fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(e, rusqlite::Error::SqliteFailure(code, _) if code.code == rusqlite::ErrorCode::DatabaseBusy || code.code == rusqlite::ErrorCode::DatabaseLocked)
}
