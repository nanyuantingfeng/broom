//! "When did I last work on this?" from sources that are more honest than mtime: coding-agent
//! sessions, shell history, git metadata and Spotlight.

use std::collections::HashSet;
use std::io::Read;
use std::path::Path;

use objc2_core_foundation::{CFDate, CFRetained, CFString};
use objc2_core_services::MDItem;
use objc2_core_services::kMDItemLastUsedDate;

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
        while let Some(p) = stack.pop() {
            let is_file = p.is_file();
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if !is_file {
                if let Ok(kids) = std::fs::read_dir(&p) {
                    stack.extend(kids.flatten().map(|e| e.path()));
                }
                continue;
            }
            if !name.ends_with(".jsonl") && !name.ends_with(".json") {
                continue;
            }
            let Ok(md) = std::fs::metadata(&p) else {
                continue;
            };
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
            let mut head = Vec::new();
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
        for a in &self.agent_dirs {
            if a.key != enc && !a.key.starts_with(&format!("{enc}-")) {
                continue;
            }
            if a.key != enc
                && let Some(owner) = Self::longest_project_for_agent_key(&a.key, all_projects)
                && owner != project
            {
                continue;
            }
            take(a.date, &a.source);
        }
        let prefix = format!("{project}/");
        // path_hits is sorted by path; scan the range that starts with the project.
        let start = self
            .path_hits
            .partition_point(|h| h.path.as_str() < project);
        for h in &self.path_hits[start..] {
            if h.path != project && !h.path.starts_with(&prefix) {
                break;
            }
            take(h.date, &h.source);
        }
        if let Some(d) = spotlight_last_used(project) {
            take(d, "Finder");
        }
        best
    }

    fn longest_project_for_agent_key(key: &str, projects: &HashSet<String>) -> Option<String> {
        let mut k = key;
        while !k.is_empty() {
            if let Some(p) = projects
                .iter()
                .find(|p| Self::trim_dashes(&Self::encode(p)) == k)
            {
                return Some(p.clone());
            }
            k = k.rsplit_once('-').map_or("", |(head, _)| head);
        }
        None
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
        // SAFETY: plain CoreServices calls with owned objects.
        // Spotlight throws an Objective-C exception for some paths (a dangling iCloud placeholder,
        // a file that went away): one is a "don't know", not a crash.
        objc2::exception::catch(|| unsafe {
            let name = CFString::from_str(path);
            let item = MDItem::new(None, Some(&name))?;
            let date = item.attribute(kMDItemLastUsedDate)?;
            // SAFETY: kMDItemLastUsedDate is a CFDate, as the Spotlight metadata documentation says.
            let date: CFRetained<CFDate> = CFRetained::cast_unchecked(date);
            Some(date.absolute_time() + crate::fmt::UNIX_TO_2001)
        })
        .ok()
        .flatten()
    })
}
