//! Maps between data-volume paths (`/System/Volumes/Data/Users/…`) and the paths users see.

use std::sync::LazyLock;

pub const DATA_ROOT: &str = "/System/Volumes/Data";

/// (user-visible prefix, data-relative prefix), longest data prefix first.
static TABLE: LazyLock<Vec<(String, String)>> = LazyLock::new(|| {
    let mut t: Vec<(String, String)> = std::fs::read_to_string("/usr/share/firmlinks")
        .map(|s| {
            s.lines()
                .filter_map(|line| {
                    let (user, data) = line.split_once('\t')?;
                    Some((user.to_string(), data.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    if t.is_empty() {
        t = [
            ("/Users", "Users"),
            ("/Applications", "Applications"),
            ("/Library", "Library"),
            ("/private", "private"),
            ("/opt", "opt"),
            ("/usr/local", "usr/local"),
        ]
        .into_iter()
        .map(|(u, d)| (u.to_string(), d.to_string()))
        .collect();
    }
    t.sort_by_key(|(_, d)| std::cmp::Reverse(d.len()));
    t
});

pub fn user_path(p: &str) -> String {
    let Some(rel) = p.strip_prefix(&format!("{DATA_ROOT}/")) else {
        return p.to_string();
    };
    for (user, data) in TABLE.iter() {
        if rel == data || rel.starts_with(&format!("{data}/")) {
            return format!("{user}{}", &rel[data.len()..]);
        }
    }
    p.to_string()
}

pub fn data_path(p: &str) -> String {
    if p.starts_with(DATA_ROOT) {
        return p.to_string();
    }
    for (user, data) in TABLE.iter() {
        if p == user || p.starts_with(&format!("{user}/")) {
            return format!("{DATA_ROOT}/{data}{}", &p[user.len()..]);
        }
    }
    p.to_string()
}
