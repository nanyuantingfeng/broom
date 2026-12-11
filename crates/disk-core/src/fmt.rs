//! Bilingual text and number formats. Every user-facing string goes through `l`.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, SystemTime};

use objc2_core_foundation::{CFArray, CFLocale, CFRetained, CFString};

use crate::paths;

/// Seconds since 1970. Every date in the engine is one of these.
pub type Timestamp = f64;

pub const UNIX_TO_2001: f64 = 978_307_200.0;

pub fn now() -> Timestamp {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Runtime language override: 0 = system/env default, 1 = English, 2 = Chinese.
static LANG_OVERRIDE: AtomicU8 = AtomicU8::new(0);

/// Sets a live process-wide language override (`Some(true)` = Chinese, `Some(false)` = English,
/// `None` = follow system / `BROOM_LANG`). Takes effect immediately on subsequent `l(...)` calls.
pub fn set_language_override(zh: Option<bool>) {
    let code = match zh {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    LANG_OVERRIDE.store(code, Ordering::Relaxed);
}

pub fn is_chinese() -> bool {
    match LANG_OVERRIDE.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    static SYSTEM_ZH: LazyLock<bool> = LazyLock::new(|| {
        if let Ok(forced) = std::env::var("BROOM_LANG").or_else(|_| std::env::var("SMD_LANG")) {
            return forced.starts_with("zh");
        }
        // SAFETY: CFLocaleCopyPreferredLanguages returns an array of CFStrings.
        let first: Option<String> = CFLocale::preferred_languages().and_then(|langs| {
            // A CFArray is always a CFArray; only the element type is asserted here.
            let arr: CFRetained<CFArray<CFString>> = unsafe { std::mem::transmute(langs) };
            arr.get(0).map(|s| s.to_string())
        });
        first.is_some_and(|l| l.starts_with("zh"))
    });
    *SYSTEM_ZH
}

/// Chinese when the user's first preferred language is Chinese, English otherwise.
pub fn l(zh: &str, en: &str) -> String {
    if is_chinese() {
        zh.to_string()
    } else {
        en.to_string()
    }
}

/// "zh" or "en": what `l` picks in this process.
pub fn language() -> &'static str {
    if is_chinese() { "zh" } else { "en" }
}

/// Decimal units, like Finder.
pub fn bytes(v: u64) -> String {
    let d = v as f64;
    if d >= 1e12 {
        format!("{:.2} TB", d / 1e12)
    } else if d >= 1e11 {
        format!("{:.0} GB", d / 1e9)
    } else if d >= 1e9 {
        format!("{:.1} GB", d / 1e9)
    } else if d >= 1e6 {
        format!("{:.0} MB", d / 1e6)
    } else if d >= 1e3 {
        format!("{:.0} KB", d / 1e3)
    } else {
        format!("{v} B")
    }
}

/// "17,685" / "1.8 万".
pub fn count(n: i64) -> String {
    if is_chinese() && n >= 10_000 {
        let s = format!("{:.1}", n as f64 / 1e4);
        return format!("{} 万", s.strip_suffix(".0").unwrap_or(&s));
    }
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    if n < 0 {
        out.push('-');
    }
    let len = digits.len();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (len - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Local calendar date parts of a unix timestamp.
pub struct Parts {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

pub fn parts(t: Timestamp) -> Parts {
    // SAFETY: localtime_r fills a caller-owned struct.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(t as libc::time_t), &mut tm);
        tm
    };
    Parts {
        year: tm.tm_year + 1900,
        month: (tm.tm_mon + 1) as u32,
        day: tm.tm_mday as u32,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
    }
}

fn days_between(then: Timestamp, now: Timestamp) -> i64 {
    ((now - then) / 86400.0) as i64
}

pub fn ago(date: Option<Timestamp>, now: Timestamp) -> String {
    let Some(date) = date else {
        return l("未知", "unknown");
    };
    let days = days_between(date, now);
    if days <= 0 {
        l("今天", "today")
    } else if days < 60 {
        l(&format!("{days} 天前"), &format!("{days}d ago"))
    } else if days < 730 {
        l(
            &format!("{} 个月前", days / 30),
            &format!("{}mo ago", days / 30),
        )
    } else {
        l(
            &format!("{} 年前", days / 365),
            &format!("{}y ago", days / 365),
        )
    }
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// "10-31 18:07" / "Oct 31, 18:07", with the year when it is not this year.
pub fn stamp(date: Timestamp, now: Timestamp) -> String {
    let p = parts(date);
    let other_year = p.year != parts(now).year;
    let time = format!("{:02}:{:02}", p.hour, p.minute);
    if is_chinese() {
        if other_year {
            format!("{}-{:02}-{:02} {time}", p.year, p.month, p.day)
        } else {
            format!("{:02}-{:02} {time}", p.month, p.day)
        }
    } else if other_year {
        format!(
            "{} {} {}, {time}",
            MONTHS[(p.month - 1) as usize],
            p.day,
            p.year
        )
    } else {
        format!("{} {}, {time}", MONTHS[(p.month - 1) as usize], p.day)
    }
}

pub fn today(now: Timestamp) -> String {
    let p = parts(now);
    format!("{}-{:02}-{:02}", p.year, p.month, p.day)
}

/// `/Users/me/x` → `~/x`.
pub fn tilde(path: &str) -> String {
    let h = paths::home_dir();
    match path.strip_prefix(&h) {
        Some(rest) => format!("~{rest}"),
        None => path.to_string(),
    }
}

pub fn days_since(then: Timestamp, now: Timestamp) -> i64 {
    ((now - then) / 86400.0) as i64
}

pub fn duration_secs(d: Duration) -> f64 {
    d.as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_language_override_switches_immediately() {
        set_language_override(Some(true));
        assert!(is_chinese());
        assert_eq!(l("中文", "English"), "中文");

        set_language_override(Some(false));
        assert!(!is_chinese());
        assert_eq!(l("中文", "English"), "English");

        set_language_override(None);
    }
}
