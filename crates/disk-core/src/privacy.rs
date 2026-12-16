//! macOS asks the user before an app reads some folders: Desktop, Documents, Downloads, iCloud
//! Drive, other apps' data, removable and network volumes. Without Full Disk Access,
//! Broom leaves those alone instead of raising a dialog: during scans and, above all,
//! during live updates.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{firmlinks, paths};

/// Checked without a prompt: reading TCC's own database never asks, it just fails.
pub fn has_full_disk_access() -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .open("/Library/Application Support/com.apple.TCC/TCC.db")
        .is_ok()
}

/// Data-volume paths that may raise a consent dialog when read.
pub static PROMPTING_ROOTS: LazyLock<Vec<String>> = LazyLock::new(|| {
    let h = paths::home_dir();
    [
        format!("{h}/Desktop"),
        format!("{h}/Documents"),
        format!("{h}/Downloads"),
        format!("{h}/Library/Mobile Documents"),
        format!("{h}/Library/CloudStorage"),
        format!("{h}/Library/Containers"),
        format!("{h}/Library/Group Containers"),
        "/Volumes".to_string(),
    ]
    .into_iter()
    .map(|p| firmlinks::data_path(&p))
    .collect()
});

/// Leave the prompting folders alone even with Full Disk Access (screenshot runs).
pub static ALWAYS_SKIP: AtomicBool = AtomicBool::new(false);

/// Folders to leave alone right now: none with Full Disk Access.
pub fn roots_to_skip() -> Vec<String> {
    if has_full_disk_access() && !ALWAYS_SKIP.load(Ordering::Relaxed) {
        Vec::new()
    } else {
        PROMPTING_ROOTS.clone()
    }
}

pub fn is_inside(raw_path: &str, roots: &[String]) -> bool {
    roots.iter().any(|r| {
        raw_path == r
            || (raw_path.starts_with(r.as_str())
                && raw_path.as_bytes().get(r.len()) == Some(&b'/'))
    })
}
