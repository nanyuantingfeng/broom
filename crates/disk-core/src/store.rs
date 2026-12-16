//! Where Broom keeps its index, history and journal, and the SQLite store in it.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::fmt;
use crate::paths;

/// `~/Library/Application Support/Broom`, or `$BROOM_HOME` when set.
pub fn support_dir() -> PathBuf {
    std::env::var("BROOM_HOME").map_or_else(
        |_| {
            PathBuf::from(paths::append(
                &paths::home_dir(),
                "Library/Application Support/Broom",
            ))
        },
        PathBuf::from,
    )
}

pub fn ensure() -> std::io::Result<()> {
    std::fs::create_dir_all(support_dir())
}

pub fn index_path(volume_uuid: &str) -> PathBuf {
    support_dir().join(format!("index-{volume_uuid}.bin"))
}

pub fn database_path() -> PathBuf {
    support_dir().join("broom.sqlite")
}

#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SQLite: {}", self.0)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Int(i64),
    Real(f64),
    Text(Option<String>),
}

impl Value {
    pub fn int(&self) -> i64 {
        match self {
            Value::Int(v) => *v,
            Value::Real(d) => *d as i64,
            Value::Text(_) => 0,
        }
    }
    pub fn real(&self) -> f64 {
        match self {
            Value::Real(v) => *v,
            Value::Int(i) => *i as f64,
            Value::Text(_) => 0.0,
        }
    }
    pub fn text(&self) -> Option<&str> {
        match self {
            Value::Text(Some(s)) => Some(s),
            _ => None,
        }
    }
}

impl rusqlite::ToSql for Value {
    fn to_sql(&self) -> rusqlite::Result<rusqlite::types::ToSqlOutput<'_>> {
        use rusqlite::types::{ToSqlOutput, Value as V, ValueRef};
        Ok(match self {
            Value::Int(v) => ToSqlOutput::Owned(V::Integer(*v)),
            Value::Real(v) => ToSqlOutput::Owned(V::Real(*v)),
            Value::Text(Some(s)) => ToSqlOutput::Borrowed(ValueRef::Text(s.as_bytes())),
            Value::Text(None) => ToSqlOutput::Owned(V::Null),
        })
    }
}

/// Thin SQLite wrapper: history of sizes per thing, and the action journal.
pub struct Store {
    db: Mutex<rusqlite::Connection>,
}

impl Store {
    pub fn new(url: &Path) -> Result<Store, StoreError> {
        // The database's own folder: a test's store stays out of the real support folder.
        if let Some(dir) = url.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let db = rusqlite::Connection::open(url).map_err(|e| StoreError(e.to_string()))?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
            PRAGMA synchronous=NORMAL;
            PRAGMA busy_timeout=5000;
            CREATE TABLE IF NOT EXISTS history(
                day TEXT NOT NULL, thing_id TEXT NOT NULL, kind TEXT NOT NULL,
                title TEXT NOT NULL, bytes INTEGER NOT NULL, reclaimable INTEGER NOT NULL,
                PRIMARY KEY(day, thing_id));
            CREATE TABLE IF NOT EXISTS volume_history(
                day TEXT PRIMARY KEY, used INTEGER NOT NULL, free INTEGER NOT NULL, scanned INTEGER NOT NULL);
            CREATE TABLE IF NOT EXISTS journal(
                id INTEGER PRIMARY KEY AUTOINCREMENT, ts REAL NOT NULL, action TEXT NOT NULL,
                item_id TEXT NOT NULL, path TEXT, command TEXT, estimated INTEGER NOT NULL,
                free_before INTEGER NOT NULL, free_after INTEGER NOT NULL, restore TEXT,
                status TEXT NOT NULL, detail TEXT);
            CREATE INDEX IF NOT EXISTS idx_journal_ts ON journal(ts DESC);
            CREATE INDEX IF NOT EXISTS idx_journal_status_path ON journal(status, path);",
        )
        .map_err(|e| StoreError(e.to_string()))?;
        Ok(Store { db: Mutex::new(db) })
    }

    pub fn open_default() -> Result<Store, StoreError> {
        let _ = ensure();
        Store::new(&database_path())
    }

    pub fn exec(&self, sql: &str) -> Result<(), StoreError> {
        self.db()
            .execute_batch(sql)
            .map_err(|e| StoreError(e.to_string()))
    }

    pub fn run(&self, sql: &str, args: &[Value]) -> Result<(), StoreError> {
        let db = self.db();
        let mut st = db
            .prepare_cached(sql)
            .map_err(|e| StoreError(e.to_string()))?;
        for (i, a) in args.iter().enumerate() {
            st.raw_bind_parameter(i + 1, a)
                .map_err(|e| StoreError(e.to_string()))?;
        }
        st.raw_execute()
            .map(|_| ())
            .map_err(|e| StoreError(e.to_string()))
    }

    pub fn query(&self, sql: &str, args: &[Value]) -> Result<Vec<Vec<Value>>, StoreError> {
        use rusqlite::types::ValueRef;
        let db = self.db();
        let mut st = db
            .prepare_cached(sql)
            .map_err(|e| StoreError(e.to_string()))?;
        let n = st.column_count();
        for (i, a) in args.iter().enumerate() {
            st.raw_bind_parameter(i + 1, a)
                .map_err(|e| StoreError(e.to_string()))?;
        }
        let mut rows = st.raw_query();
        let mut out = Vec::new();
        while let Some(row) = rows.next().map_err(|e| StoreError(e.to_string()))? {
            let mut r = Vec::with_capacity(n);
            for c in 0..n {
                r.push(
                    match row.get_ref(c).map_err(|e| StoreError(e.to_string()))? {
                        ValueRef::Integer(i) => Value::Int(i),
                        ValueRef::Real(f) => Value::Real(f),
                        ValueRef::Null => Value::Text(None),
                        ValueRef::Text(t) => {
                            Value::Text(Some(String::from_utf8_lossy(t).into_owned()))
                        }
                        ValueRef::Blob(b) => {
                            Value::Text(Some(String::from_utf8_lossy(b).into_owned()))
                        }
                    },
                );
            }
            out.push(r);
        }
        Ok(out)
    }

    fn db(&self) -> std::sync::MutexGuard<'_, rusqlite::Connection> {
        // A poisoned lock only means another query panicked while holding it: the connection is still usable.
        self.db
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn today(now: f64) -> String {
        fmt::today(now)
    }
}
