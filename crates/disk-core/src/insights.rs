//! "When did I last work on this?" from sources that are more honest than mtime: coding-agent
//! sessions, shell history, git metadata and Spotlight.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::Path;

use objc2_core_foundation::{CFArray, CFDate, CFString, CFType, CFURL};
use objc2_core_services::{MDItem, kMDItemLastUsedDate, kMDItemWhereFroms};

use crate::fmt::Timestamp;
use crate::paths;

#[derive(Clone, Debug, PartialEq)]
pub struct ActivitySignal {
    pub date: Timestamp,
    pub source: String,
}

#[derive(Clone, Debug, Default)]
struct AgentDir {
    /// The encoded project path, dashes trimmed.
    key: String,
    date: Timestamp,
    source: String,
}

#[derive(Clone, Debug)]
struct PathHit {
    path: String,
    date: Timestamp,
    source: String,
}

pub struct ActivityIndex {
    agent_dirs: Vec<AgentDir>,
    /// Sorted by path.
    path_hits: Vec<PathHit>,
    home: String,
}

impl ActivityIndex {
    pub fn new() -> ActivityIndex {
        ActivityIndex::at(crate::fmt::now())
    }

    pub fn at(now: Timestamp) -> ActivityIndex {
        let home = paths::home_dir();
        let mut ix = ActivityIndex {
            agent_dirs: Vec::new(),
            path_hits: Vec::new(),
            home: home.clone(),
        };
        ix.load_agent_dir(&format!("{home}/.claude/projects"), "Claude Code");
        ix.load_agent_dir(&format!("{home}/.omp/agent/sessions"), "OMP");
        ix.load_agent_dir(&format!("{home}/.pi/agent/sessions"), "pi");
        ix.load_codex(&format!("{home}/.codex/sessions"), now - 400.0 * 86400.0);
        ix.load_fish(&format!("{home}/.local/share/fish/fish_history"));
        ix.load_zsh(&format!("{home}/.zsh_history"));
        ix.path_hits.sort_by(|a, b| a.path.cmp(&b.path));
        ix
    }

    /// Claude Code style: every character outside `[A-Za-z0-9-]` becomes "-".
    pub fn encode(path: &str) -> String {
        path.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    }

    fn trim_dashes(s: &str) -> &str {
        s.trim_matches('-')
    }

    fn load_agent_dir(&mut self, dir: &str, source: &str) {
        let Ok(names) = std::fs::read_dir(dir) else {
            return;
        };
        for n in names.flatten() {
            let p = n.path();
            let Some(d) = newest_file_date(&p) else {
                continue;
            };
            self.agent_dirs.push(AgentDir {
                key: Self::trim_dashes(&n.file_name().to_string_lossy()).to_string(),
                date: d,
                source: source.to_string(),
            });
        }
    }

    fn load_codex(&mut self, dir: &str, since: Timestamp) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut stack: Vec<std::path::PathBuf> = entries.flatten().map(|e| e.path()).collect();
        let mut head = Vec::with_capacity(8192);
        while let Some(p) = stack.pop() {
            let Ok(md) = std::fs::metadata(&p) else {
                continue;
            };
            if md.is_dir() {
                if let Ok(kids) = std::fs::read_dir(&p) {
                    stack.extend(kids.flatten().map(|e| e.path()));
                }
                continue;
            }
            if !md.is_file() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.ends_with(".jsonl") && !name.ends_with(".json") {
                continue;
            }
            let m = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0.0, |d| d.as_secs_f64());
            if m < since {
                continue;
            }
            let Ok(mut fh) = std::fs::File::open(&p) else {
                continue;
            };
            head.clear();
            if fh.by_ref().take(8192).read_to_end(&mut head).is_err() {
                continue;
            }
            let s = String::from_utf8_lossy(&head);
            let Some(rest) = s.split("\"cwd\":\"").nth(1) else {
                continue;
            };
            let Some(cwd) = rest.split('"').next() else {
                continue;
            };
            if cwd.is_empty() {
                continue;
            }
            self.path_hits.push(PathHit {
                path: cwd.to_string(),
                date: m,
                source: "Codex".into(),
            });
        }
    }

    fn load_fish(&mut self, path: &str) {
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let home = self.home.clone();
        let expand = |p: &str| -> String {
            if p == "~" {
                home.clone()
            } else if let Some(rest) = p.strip_prefix("~/") {
                format!("{home}{rest}")
            } else {
                p.to_string()
            }
        };
        let mut when: Option<Timestamp> = None;
        let mut cmd: Option<String> = None;
        let mut in_paths = false;
        for line in text.lines().filter(|l| !l.is_empty()) {
            if let Some(c) = line.strip_prefix("- cmd: ") {
                if let Some(c) = cmd.take() {
                    self.note_cd(&c, when, &expand);
                }
                cmd = Some(c.to_string());
                when = None;
                in_paths = false;
            } else if let Some(t) = line.strip_prefix("  when: ") {
                when = t.trim().parse::<f64>().ok();
            } else if line.starts_with("  paths:") {
                in_paths = true;
            } else if in_paths
                && let (Some(p), Some(w)) = (line.strip_prefix("    - "), when)
                && expand(p).starts_with('/')
            {
                self.path_hits.push(PathHit {
                    path: expand(p),
                    date: w,
                    source: "shell".into(),
                });
            }
        }
        if let Some(c) = cmd.take() {
            self.note_cd(&c, when, &expand);
        }
    }

    /// A `cd` line names a folder the person was working in.
    fn note_cd(&mut self, cmd: &str, when: Option<Timestamp>, expand: &dyn Fn(&str) -> String) {
        let (Some(w), Some(target)) = (when, cmd.strip_prefix("cd ")) else {
            return;
        };
        let target = target.trim();
        if target.starts_with('/') || target.starts_with('~') {
            self.path_hits.push(PathHit {
                path: expand(target),
                date: w,
                source: "shell".into(),
            });
        }
    }

    fn load_zsh(&mut self, path: &str) {
        let Ok(data) = std::fs::read(path) else {
            return;
        };
        let text = String::from_utf8_lossy(&data);
        for line in text.lines().filter(|l| l.starts_with(": ")) {
            // ": 1700000000:0;cd ~/workspace/foo"
            let Some((stamp, cmd)) = line[2..].split_once(';') else {
                continue;
            };
            let Some(ts) = stamp
                .split(':')
                .next()
                .and_then(|t| t.trim().parse::<f64>().ok())
            else {
                continue;
            };
            let Some(target) = cmd.strip_prefix("cd ") else {
                continue;
            };
            let target = target.trim();
            let target = if target == "~" {
                self.home.clone()
            } else if let Some(rest) = target.strip_prefix("~/") {
                format!("{}{rest}", self.home)
            } else {
                target.to_string()
            };
            if target.starts_with('/') {
                self.path_hits.push(PathHit {
                    path: target,
                    date: ts,
                    source: "shell".into(),
                });
            }
        }
    }

    /// Precomputes latest activity for every project in `all_projects` in O(P + A*D + H) time
    /// instead of O(P^2 * A * D), and queries Spotlight in parallel.
    pub fn batch_project_activity(
        &self,
        all_projects: &HashSet<String>,
    ) -> HashMap<String, ActivitySignal> {
        let mut encoded_to_project: HashMap<String, &str> =
            HashMap::with_capacity(all_projects.len());
        for p in all_projects {
            let enc = Self::encode(p);
            let trimmed = Self::trim_dashes(&enc);
            if !trimmed.is_empty() {
                encoded_to_project.insert(trimmed.to_string(), p.as_str());
            }
        }

        let mut best: HashMap<&str, ActivitySignal> = HashMap::with_capacity(all_projects.len());
        // Assign each agent dir once to its longest matching project in O(D).
        for a in &self.agent_dirs {
            let mut k = a.key.as_str();
            while !k.is_empty() {
                if let Some(&owner) = encoded_to_project.get(k) {
                    best.entry(owner)
                        .and_modify(|b| {
                            if a.date > b.date {
                                b.date = a.date;
                                b.source.clone_from(&a.source);
                            }
                        })
                        .or_insert_with(|| ActivitySignal {
                            date: a.date,
                            source: a.source.clone(),
                        });
                    break;
                }
                k = k.rsplit_once('-').map_or("", |(head, _)| head);
            }
        }

        // Scan sorted path_hits once per project.
        for p in all_projects {
            let start = self
                .path_hits
                .partition_point(|h| h.path.as_str() < p.as_str());
            for h in &self.path_hits[start..] {
                if h.path != *p
                    && !(h.path.starts_with(p.as_str())
                        && h.path.as_bytes().get(p.len()) == Some(&b'/'))
                {
                    break;
                }
                best.entry(p.as_str())
                    .and_modify(|b| {
                        if h.date > b.date {
                            b.date = h.date;
                            b.source.clone_from(&h.source);
                        }
                    })
                    .or_insert_with(|| ActivitySignal {
                        date: h.date,
                        source: h.source.clone(),
                    });
            }
        }

        // Spotlight IPC in parallel (bounded worker pool).
        let projects_vec: Vec<&str> = all_projects.iter().map(|s| s.as_str()).collect();
        let spotlight: Vec<Option<Timestamp>> = if projects_vec.len() <= 2 {
            projects_vec
                .iter()
                .map(|p| spotlight_last_used(p))
                .collect()
        } else {
            let slots: Vec<std::sync::Mutex<Option<Timestamp>>> =
                (0..projects_vec.len()).map(|_| std::sync::Mutex::new(None)).collect();
            let next = std::sync::atomic::AtomicUsize::new(0);
            let n_workers = projects_vec.len().min(crate::sys::default_threads().min(6));
            std::thread::scope(|s| {
                for _ in 0..n_workers {
                    s.spawn(|| loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        if i >= projects_vec.len() {
                            break;
                        }
                        if let Some(d) = spotlight_last_used(projects_vec[i]) {
                            *slots[i].lock().expect("slot lock") = Some(d);
                        }
                    });
                }
            });
            slots
                .into_iter()
                .map(|m| m.into_inner().expect("slot lock"))
                .collect()
        };

        for (p, d) in projects_vec.into_iter().zip(spotlight) {
            if let Some(d) = d {
                best.entry(p)
                    .and_modify(|b| {
                        if d > b.date {
                            b.date = d;
                            b.source = "Finder".to_string();
                        }
                    })
                    .or_insert_with(|| ActivitySignal {
                        date: d,
                        source: "Finder".to_string(),
                    });
            }
        }

        best.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
    }

    /// Latest activity for a project directory. Among agent dirs the longest matching project
    /// wins, so "dmwc-fine" sessions don't count for "dmwc".
    pub fn last_activity_for_project(
        &self,
        project: &str,
        all_projects: &HashSet<String>,
    ) -> Option<ActivitySignal> {
        let mut best: Option<ActivitySignal> = None;
        let mut take = |d: Timestamp, s: &str| {
            if best.as_ref().is_none_or(|b| d > b.date) {
                best = Some(ActivitySignal {
                    date: d,
                    source: s.to_string(),
                });
            }
        };
        let encoded = Self::encode(project);
        let enc = Self::trim_dashes(&encoded);
        let mut encoded_projects: Option<HashMap<String, &str>> = None;
        for a in &self.agent_dirs {
            if a.key != enc
                && !(a.key.starts_with(enc) && a.key.as_bytes().get(enc.len()) == Some(&b'-'))
            {
                continue;
            }
            if a.key != enc {
                let map = encoded_projects.get_or_insert_with(|| {
                    all_projects
                        .iter()
                        .map(|p| (Self::trim_dashes(&Self::encode(p)).to_string(), p.as_str()))
                        .collect()
                });
                let mut k = a.key.as_str();
                let mut owner = None;
                while !k.is_empty() {
                    if let Some(&p) = map.get(k) {
                        owner = Some(p);
                        break;
                    }
                    k = k.rsplit_once('-').map_or("", |(head, _)| head);
                }
                if let Some(owner) = owner
                    && owner != project
                {
                    continue;
                }
            }
            take(a.date, &a.source);
        }
        // path_hits is sorted by path; scan the range that starts with the project.
        let start = self
            .path_hits
            .partition_point(|h| h.path.as_str() < project);
        for h in &self.path_hits[start..] {
            if h.path != project
                && !(h.path.starts_with(project)
                    && h.path.as_bytes().get(project.len()) == Some(&b'/'))
            {
                break;
            }
            take(h.date, &h.source);
        }
        if let Some(d) = spotlight_last_used(project) {
            take(d, "Finder");
        }
        best
    }
}

impl Default for ActivityIndex {
    fn default() -> Self {
        Self::new()
    }
}

fn newest_file_date(dir: &Path) -> Option<Timestamp> {
    let mut newest: Option<Timestamp> = None;
    for i in std::fs::read_dir(dir).ok()?.flatten() {
        let Ok(md) = std::fs::metadata(i.path()) else {
            continue;
        };
        let Ok(m) = md.modified() else { continue };
        let m = m.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs_f64();
        if newest.is_none_or(|n| m > n) {
            newest = Some(m);
        }
    }
    newest
}

/// When the user last opened `path`, according to Spotlight.
pub fn spotlight_last_used(path: &str) -> Option<Timestamp> {
    objc2::rc::autoreleasepool(|_| {
        let name = CFString::from_str(path);
        // Spotlight throws an Objective-C exception for some paths (a dangling iCloud placeholder,
        // a file that went away): one is a "don't know", not a crash. Keep `name` outside `catch`
        // so it is always released even if an ObjC exception unwinds.
        let item = objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
            MDItem::new(None, Some(&name))
        }))
        .ok()
        .flatten()?;
        let val = objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
            item.attribute(kMDItemLastUsedDate)
        }))
        .ok()
        .flatten()?;
        let date = val.downcast::<CFDate>().ok()?;
        Some(date.absolute_time() + crate::fmt::UNIX_TO_2001)
    })
}

/// Fetches both `kMDItemLastUsedDate` and `kMDItemWhereFroms` using a single Spotlight `MDItem`
/// lookup, safely downcasting each CoreFoundation value (`kMDItemWhereFroms` is a `CFArray` of
/// `CFString` per Apple's `MDItem.h`, with defensive fallback for `CFURL`).
pub fn spotlight_last_used_and_where_froms(path: &str) -> (Option<Timestamp>, Vec<String>) {
    objc2::rc::autoreleasepool(|_| {
        let name = CFString::from_str(path);
        let Some(item) = objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
            MDItem::new(None, Some(&name))
        }))
        .ok()
        .flatten() else {
            return (None, Vec::new());
        };

        let last_used = objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
            item.attribute(kMDItemLastUsedDate)
        }))
        .ok()
        .flatten()
        .and_then(|v| v.downcast::<CFDate>().ok())
        .map(|d| d.absolute_time() + crate::fmt::UNIX_TO_2001);

        let where_froms = objc2::exception::catch(std::panic::AssertUnwindSafe(|| unsafe {
            item.attribute(kMDItemWhereFroms)
        }))
        .ok()
        .flatten()
        .and_then(|v| v.downcast::<CFArray>().ok())
        .map(|arr| {
            let mut out = Vec::with_capacity(arr.len());
            for i in 0..arr.len() {
                // SAFETY: `i < arr.len()`; CFArray elements are non-null CFType pointers.
                let ptr = unsafe { arr.value_at_index(i as isize) };
                if ptr.is_null() {
                    continue;
                }
                let elem: &CFType = unsafe { &*ptr.cast::<CFType>() };
                if let Some(s) = elem.downcast_ref::<CFString>() {
                    out.push(s.to_string());
                } else if let Some(u) = elem.downcast_ref::<CFURL>() {
                    out.push(u.string().to_string());
                }
            }
            out
        })
        .unwrap_or_default();

        (last_used, where_froms)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_project_activity_matches_longest_project_prefix() {
        let idx = ActivityIndex {
            agent_dirs: vec![
                AgentDir {
                    key: "Users-me-dev-dmwc-fine".into(),
                    date: 200.0,
                    source: "Claude Code".into(),
                },
                AgentDir {
                    key: "Users-me-dev-dmwc-sub".into(),
                    date: 150.0,
                    source: "Claude Code".into(),
                },
            ],
            path_hits: vec![PathHit {
                path: "/Users/me/dev/dmwc/src/main.rs".into(),
                date: 120.0,
                source: "shell".into(),
            }],
            home: "/Users/me/".into(),
        };
        let projects: HashSet<String> = [
            "/Users/me/dev/dmwc".to_string(),
            "/Users/me/dev/dmwc-fine".to_string(),
        ]
        .into_iter()
        .collect();

        let batch = idx.batch_project_activity(&projects);
        assert_eq!(batch["/Users/me/dev/dmwc-fine"].date, 200.0);
        assert_eq!(batch["/Users/me/dev/dmwc"].date, 150.0);
        assert_eq!(
            batch.get("/Users/me/dev/dmwc"),
            idx.last_activity_for_project("/Users/me/dev/dmwc", &projects)
                .as_ref()
        );
        assert_eq!(
            batch.get("/Users/me/dev/dmwc-fine"),
            idx.last_activity_for_project("/Users/me/dev/dmwc-fine", &projects)
                .as_ref()
        );
    }
}
