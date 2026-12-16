//! Maps between data-volume paths (`/System/Volumes/Data/Users/…`) and the paths users see.

use std::sync::LazyLock;

pub const DATA_ROOT: &str = "/System/Volumes/Data";
const DATA_ROOT_SLASH: &str = "/System/Volumes/Data/";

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

#[inline]
fn has_path_prefix(s: &str, prefix: &str) -> bool {
    s == prefix || (s.starts_with(prefix) && s.as_bytes().get(prefix.len()) == Some(&b'/'))
}

pub fn user_path(p: &str) -> String {
    let Some(rel) = p.strip_prefix(DATA_ROOT_SLASH) else {
        return p.to_string();
    };
    for (user, data) in TABLE.iter() {
        if has_path_prefix(rel, data) {
            let rest = &rel[data.len()..];
            let mut out = String::with_capacity(user.len() + rest.len());
            out.push_str(user);
            out.push_str(rest);
            return out;
        }
    }
    p.to_string()
}

pub fn data_path(p: &str) -> String {
    if has_path_prefix(p, DATA_ROOT) {
        return p.to_string();
    }
    for (user, data) in TABLE.iter() {
        if has_path_prefix(p, user) {
            let rest = &p[user.len()..];
            let mut out = String::with_capacity(DATA_ROOT_SLASH.len() + data.len() + rest.len());
            out.push_str(DATA_ROOT_SLASH);
            out.push_str(data);
            out.push_str(rest);
            return out;
        }
    }
    p.to_string()
}
