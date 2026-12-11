//! Path helpers that behave like `NSString`'s, which the engine's rules are written against.

use std::path::{Path, PathBuf};

pub fn home_dir() -> String {
    std::env::var("HOME").unwrap_or_else(|_| "/".into())
}

pub fn last_component(path: &str) -> &str {
    let p = path.trim_end_matches('/');
    if p.is_empty() {
        return "/";
    }
    p.rsplit('/').next().unwrap_or(p)
}

/// "/a/b" → "/a"; "/a" → "/"; "/" → "/".
pub fn deleting_last(path: &str) -> String {
    let p = path.trim_end_matches('/');
    if p.is_empty() || !p.contains('/') {
        return String::from("/");
    }
    let (dir, _) = p.rsplit_once('/').expect("checked");
    if dir.is_empty() {
        String::from("/")
    } else {
        dir.to_string()
    }
}

pub fn append(dir: &str, name: &str) -> String {
    if dir.ends_with('/') {
        format!("{dir}{name}")
    } else {
        format!("{dir}/{name}")
    }
}

/// `standardizingPath`: expands `~`, resolves `.` and `..` without reading the disk, drops
/// trailing slashes and a leading `/private` when the shorter path exists.
pub fn standardize(path: &str) -> String {
    let expanded: String = if path == "~" {
        home_dir()
    } else if let Some(rest) = path.strip_prefix("~/") {
        append(&home_dir(), rest)
    } else {
        path.to_string()
    };
    let absolute = expanded.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for comp in expanded.split('/') {
        match comp {
            "" | "." => {}
            ".." => {
                // ".." at the root stays only in a relative path.
                if parts.pop().is_none() && !absolute {
                    parts.push(comp);
                }
            }
            c => parts.push(c),
        }
    }
    let mut out = parts.join("/");
    if absolute {
        out.insert(0, '/');
    }
    if let Some(rest) = out.strip_prefix("/private/") {
        if Path::new(&format!("/{rest}")).exists() {
            out = format!("/{rest}");
        }
    }
    if out.is_empty() && !absolute {
        out.push('.');
    }
    out
}

/// The canonical path (symlinks resolved) of what is at `path` now, or its standardized
/// spelling when nothing is there.
pub fn canonical(path: &str) -> String {
    std::fs::canonicalize(path).map_or_else(
        |_| standardize(path),
        |p: PathBuf| p.to_string_lossy().into_owned(),
    )
}

pub fn is_directory(path: &str) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_dir())
}

pub fn is_symlink(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink())
}

pub fn exists(path: &str) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standardize_is_lexical() {
        assert_eq!(standardize("/a/b/../c/."), "/a/c");
        assert_eq!(standardize("/a/b/"), "/a/b");
        assert_eq!(deleting_last("/a/b/c"), "/a/b");
        assert_eq!(deleting_last("/a"), "/");
        assert_eq!(last_component("/a/b.app/"), "b.app");
    }
}
