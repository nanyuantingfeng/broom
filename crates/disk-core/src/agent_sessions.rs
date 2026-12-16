//! AI Agent Session scanner & organizer.
//!
//! Discovers conversation sessions and auxiliary bloat (file-history snapshots, debug logs,
//! temporary state files, uploaded screenshots, scratch workspaces) left behind by local AI
//! coding agents on macOS:
//! - Claude Code (`~/.claude`)
//! - Codex CLI (`~/.codex`)
//! - Antigravity / Gemini (`~/.gemini/antigravity-cli`, `~/.gemini/antigravity`)
//! - Pi (`~/.pi/agent`)
//! - OpenCode (`~/.local/share/opencode`)
//! - Cline & Roo Code (VS Code globalStorage tasks)
//! - Cursor & Windsurf (workspaceStorage per-project history)
//! - Zed (`~/Library/Application Support/Zed/threads` & `hang_traces`)
//!
//! Safety guarantees:
//! - Never touches configuration, credentials, OAuth tokens, skills, plugins, hooks, rules,
//!   or memory files (`is_protected_agent_path`).
//! - Every emitted item passes `guards::is_denied`.
//! - Sessions modified within the last 30 minutes are flagged `is_active = true` so callers
//!   keep live sessions locked against accidental cleanup.
//! - Conversation sessions default to `Tier::Yours` (`ReclaimAction::Trash` / trash-only
//!   `Compound`), so everything is recoverable from macOS Trash.

use std::collections::{HashMap, HashSet};
use std::io::Read as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::fmt::{self, l};
use crate::guards;
use crate::model::{ReclaimAction, ReclaimItem, Tier};
use crate::paths;
use crate::tree::ScanTree;

/// Sessions modified within the last 30 minutes are treated as live/active and protected.
pub const ACTIVE_WINDOW_SECS: f64 = 30.0 * 60.0;
/// Threshold (20 MB) above which a session is highlighted as oversized ("胖会话").
pub const OVERSIZED_BYTES: u64 = 20 * 1024 * 1024;
/// Threshold (1 MB) for emitting a separate "slim attachments only" action inside a session.
const SLIM_COMPANION_MIN_BYTES: u64 = 1024 * 1024;
/// Ignore tiny noise entries under 4 KB unless they are real user sessions.
const MIN_COMPANION_BYTES: u64 = 4 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentKind {
    ClaudeCode,
    Codex,
    Antigravity,
    Omp,
    Pi,
    OpenCode,
    Cline,
    RooCode,
    Cursor,
    Windsurf,
    Zed,
}

impl AgentKind {
    pub const ALL: [AgentKind; 11] = [
        AgentKind::ClaudeCode,
        AgentKind::Codex,
        AgentKind::Antigravity,
        AgentKind::Omp,
        AgentKind::Pi,
        AgentKind::OpenCode,
        AgentKind::Cline,
        AgentKind::RooCode,
        AgentKind::Cursor,
        AgentKind::Windsurf,
        AgentKind::Zed,
    ];

    pub fn id(self) -> &'static str {
        match self {
            AgentKind::ClaudeCode => "claude",
            AgentKind::Codex => "codex",
            AgentKind::Antigravity => "antigravity",
            AgentKind::Omp => "omp",
            AgentKind::Pi => "pi",
            AgentKind::OpenCode => "opencode",
            AgentKind::Cline => "cline",
            AgentKind::RooCode => "roo",
            AgentKind::Cursor => "cursor",
            AgentKind::Windsurf => "windsurf",
            AgentKind::Zed => "zed",
        }
    }

    pub fn from_filter(s: &str) -> Option<AgentKind> {
        let lower = s.trim().to_ascii_lowercase();
        match lower.as_str() {
            "claude" | "claude-code" | "claudecode" => Some(AgentKind::ClaudeCode),
            "codex" => Some(AgentKind::Codex),
            "antigravity" | "agy" | "gemini" => Some(AgentKind::Antigravity),
            "omp" | "oh-my-pi" | "ohmypi" => Some(AgentKind::Omp),
            "pi" => Some(AgentKind::Pi),
            "opencode" => Some(AgentKind::OpenCode),
            "cline" => Some(AgentKind::Cline),
            "roo" | "roocode" | "roo-code" => Some(AgentKind::RooCode),
            "cursor" => Some(AgentKind::Cursor),
            "windsurf" => Some(AgentKind::Windsurf),
            "zed" => Some(AgentKind::Zed),
            _ => None,
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            AgentKind::ClaudeCode => "Claude Code",
            AgentKind::Codex => "Codex",
            AgentKind::Antigravity => "Antigravity",
            AgentKind::Omp => "OMP",
            AgentKind::Pi => "Pi",
            AgentKind::OpenCode => "OpenCode",
            AgentKind::Cline => "Cline",
            AgentKind::RooCode => "Roo Code",
            AgentKind::Cursor => "Cursor",
            AgentKind::Windsurf => "Windsurf",
            AgentKind::Zed => "Zed",
        }
    }

    /// Accent color (0xRRGGBB) aligned with each tool's visual identity.
    pub fn accent_rgb(self) -> u32 {
        match self {
            AgentKind::ClaudeCode => 0xd97757,
            AgentKind::Codex => 0x10a37f,
            AgentKind::Antigravity => 0x4285f4,
            AgentKind::Omp => 0xea580c,
            AgentKind::Pi => 0x8b5cf6,
            AgentKind::OpenCode => 0x06b6d4,
            AgentKind::Cline => 0x6366f1,
            AgentKind::RooCode => 0xec4899,
            AgentKind::Cursor => 0x0ea5e9,
            AgentKind::Windsurf => 0x14b8a6,
            AgentKind::Zed => 0xf59e0b,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SessionEntryKind {
    /// A real user conversation / task session (Trash-recoverable).
    Session,
    /// Auxiliary bloat: snapshots, debug logs, temp files, paste caches, crash dumps.
    Companion,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionEntry {
    pub id: String,
    pub agent: AgentKind,
    pub entry_kind: SessionEntryKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subtitle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_exists: Option<bool>,
    pub bytes: u64,
    /// Separable companion bloat inside this session (e.g. `.user_uploaded`, `scratch/`).
    pub companion_bytes: u64,
    pub modified: f64,
    /// True when written within `ACTIVE_WINDOW_SECS`; UI locks it against accidental cleanup.
    pub is_active: bool,
    pub item: ReclaimItem,
    /// Optional companion-only cleanup action (slims attachments/scratch while keeping transcript).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slim_item: Option<ReclaimItem>,
}

impl AgentSessionEntry {
    pub fn is_orphan(&self) -> bool {
        self.entry_kind == SessionEntryKind::Session && self.project_exists == Some(false)
    }

    pub fn is_oversized(&self) -> bool {
        self.bytes >= OVERSIZED_BYTES
    }

    pub fn is_older_than_days(&self, now: f64, days: u64) -> bool {
        self.modified > 0.0 && (now - self.modified) >= (days as f64) * 86_400.0
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionsReport {
    pub created_at: f64,
    pub entries: Vec<AgentSessionEntry>,
}

impl AgentSessionsReport {
    pub fn total_bytes(&self) -> u64 {
        self.entries.iter().map(|e| e.bytes).sum()
    }

    pub fn session_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.entry_kind == SessionEntryKind::Session)
            .count()
    }

    pub fn orphan_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_orphan()).count()
    }

    pub fn orphan_bytes(&self) -> u64 {
        self.entries
            .iter()
            .filter(|e| e.is_orphan())
            .map(|e| e.bytes)
            .sum()
    }

    pub fn companion_bytes(&self) -> u64 {
        self.entries
            .iter()
            .map(|e| {
                if e.entry_kind == SessionEntryKind::Companion {
                    e.bytes
                } else {
                    e.companion_bytes
                }
            })
            .sum()
    }

    pub fn active_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_active).count()
    }

    pub fn oversized_count(&self) -> usize {
        self.entries.iter().filter(|e| e.is_oversized()).count()
    }

    /// Every `ReclaimItem` cleanable from this report (both primary items and slim companion items).
    pub fn all_reclaim_items(&self) -> Vec<ReclaimItem> {
        let mut out = Vec::with_capacity(self.entries.len());
        for e in &self.entries {
            out.push(e.item.clone());
            if let Some(slim) = &e.slim_item {
                out.push(slim.clone());
            }
        }
        out
    }

    /// Removes completed item IDs after cleanup (either whole entries or their `slim_item`).
    pub fn prune_done(&mut self, done_ids: &HashSet<String>) {
        self.entries.retain(|e| !done_ids.contains(&e.item.id));
        for e in &mut self.entries {
            if let Some(slim) = &e.slim_item
                && done_ids.contains(&slim.id)
            {
                let freed = slim.bytes;
                e.bytes = e.bytes.saturating_sub(freed);
                e.item.bytes = e.item.bytes.saturating_sub(freed);
                e.item.estimate = e.item.estimate.saturating_sub(freed);
                e.companion_bytes = 0;
                e.slim_item = None;
            }
        }
    }
}

/// Hard whitelist for AI Agent config, credentials, skills, hooks, plugins, rules, and memory.
/// Returns `true` if `path` must NEVER be emitted as a cleanable session or companion item.
pub fn is_protected_agent_path(path: &str) -> bool {
    if guards::is_denied(path) {
        return true;
    }
    let p = Path::new(path);
    let Some(file_name) = p.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    let lower_name = file_name.to_ascii_lowercase();

    const PROTECTED_EXACT: &[&str] = &[
        "settings.json",
        "settings.json.bak",
        "auth.json",
        "account.json",
        "config.toml",
        "config.json",
        "config.yml",
        "config.yaml",
        "mcp.json",
        "models.json",
        "models.yml",
        "models.yaml",
        "models-store.json",
        "model-prefs.json",
        "claude.md",
        "agents.md",
        "gemini.md",
        "opencode.json",
        "opencode.jsonc",
        "tui.json",
        "tui.jsonc",
        "cli.json",
        "service.json",
        "installation_id",
        "install-id",
        ".codex-global-state.json",
        ".codex-global-state.json.bak",
        "antigravity_state.pbtxt",
        "conversation_summaries.db",
        "opencode.db",
        "agent.db",
        "history.db",
        "models.db",
        "stats.db",
        "skill-descriptions.db",
    ];
    if PROTECTED_EXACT.contains(&lower_name.as_str()) {
        return true;
    }
    if lower_name.contains("oauth")
        || lower_name.contains("credential")
        || lower_name.contains("secret")
        || lower_name.ends_with(".key")
        || lower_name.ends_with(".pem")
    {
        return true;
    }

    const PROTECTED_COMPONENTS: &[&str] = &[
        "skills",
        "hooks",
        "plugins",
        "extensions",
        "memory",
        "rules",
        "builtin",
        "bin",
        "agents",
        "mcp",
        ".git",
    ];
    for comp in p.components() {
        let s = comp.as_os_str().to_string_lossy().to_ascii_lowercase();
        if PROTECTED_COMPONENTS.contains(&s.as_str()) {
            return true;
        }
    }
    false
}

/// Scans all known local AI agent session stores on macOS.
pub fn scan(tree: Option<&ScanTree>) -> AgentSessionsReport {
    scan_at(&paths::home_dir(), tree, fmt::now())
}

/// Deterministic scan rooted at `home` and timestamp `now` (used by tests and `scan`).
pub fn scan_at(home: &str, tree: Option<&ScanTree>, now: f64) -> AgentSessionsReport {
    let home = home.trim_end_matches('/');

    // Run independent agent scanners concurrently to hide directory/file I/O latency.
    let mut entries = std::thread::scope(|s| {
        let h_claude = s.spawn(|| {
            let mut v = Vec::new();
            scan_claude_code(home, tree, now, &mut v);
            v
        });
        let h_codex = s.spawn(|| {
            let mut v = Vec::new();
            scan_codex(home, tree, now, &mut v);
            v
        });
        let h_ag = s.spawn(|| {
            let mut v = Vec::new();
            scan_antigravity(home, tree, now, &mut v);
            v
        });
        let h_omp = s.spawn(|| {
            let mut v = Vec::new();
            scan_omp(home, tree, now, &mut v);
            v
        });
        let h_pi = s.spawn(|| {
            let mut v = Vec::new();
            scan_pi(home, tree, now, &mut v);
            v
        });
        let h_oc = s.spawn(|| {
            let mut v = Vec::new();
            scan_opencode(home, tree, now, &mut v);
            v
        });
        let h_ide = s.spawn(|| {
            let mut v = Vec::new();
            scan_vscode_task_agent(
                home,
                AgentKind::Cline,
                "saoudrizwan.claude-dev",
                tree,
                now,
                &mut v,
            );
            scan_vscode_task_agent(
                home,
                AgentKind::RooCode,
                "rooveterinaryinc.roo-cline",
                tree,
                now,
                &mut v,
            );
            scan_ide_workspace_storage(home, AgentKind::Cursor, "Cursor", tree, now, &mut v);
            scan_ide_workspace_storage(home, AgentKind::Windsurf, "Windsurf", tree, now, &mut v);
            scan_zed(home, tree, now, &mut v);
            v
        });

        let mut all = Vec::new();
        for h in [h_claude, h_codex, h_ag, h_omp, h_pi, h_oc, h_ide] {
            if let Ok(mut v) = h.join() {
                all.append(&mut v);
            }
        }
        all
    });

    // Sort largest first, then newest first for stable presentation.
    entries.sort_by(|a, b| {
        b.bytes.cmp(&a.bytes).then_with(|| {
            b.modified
                .partial_cmp(&a.modified)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
    });

    AgentSessionsReport {
        created_at: now,
        entries,
    }
}

// ---------------------------------------------------------------------------
// Per-agent scanners
// ---------------------------------------------------------------------------

fn scan_claude_code(
    home: &str,
    tree: Option<&ScanTree>,
    now: f64,
    out: &mut Vec<AgentSessionEntry>,
) {
    let root = format!("{home}/.claude");
    if !Path::new(&root).is_dir() {
        return;
    }

    // 1. Conversation sessions under ~/.claude/projects/<encoded-cwd>/*.jsonl
    let projects_dir = format!("{root}/projects");
    if let Ok(proj_entries) = std::fs::read_dir(&projects_dir) {
        for proj_ent in proj_entries.flatten() {
            let proj_path = proj_ent.path();
            if !proj_path.is_dir() {
                continue;
            }
            let encoded_name = proj_ent.file_name().to_string_lossy().into_owned();
            let decoded_fallback = decode_claude_project_dir(&encoded_name, home);

            let Ok(files) = std::fs::read_dir(&proj_path) else {
                continue;
            };
            let mut subdirs: HashMap<String, PathBuf> = HashMap::new();
            let mut jsonls: Vec<PathBuf> = Vec::new();
            for f in files.flatten() {
                let p = f.path();
                if p.is_dir() {
                    if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                        subdirs.insert(name.to_string(), p);
                    }
                } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    jsonls.push(p);
                }
            }

            for file in jsonls {
                let file_str = file.to_string_lossy().into_owned();
                if is_protected_agent_path(&file_str) {
                    continue;
                }
                let stem = file
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("session")
                    .to_string();
                let mut action_paths = vec![file_str.clone()];
                let mut bytes = measure_path(&file_str, tree);
                let mut modified = file_mtime(&file);

                // Include sibling subagent directory `<session-uuid>/` if present.
                if let Some(sub) = subdirs.get(&stem) {
                    let sub_str = sub.to_string_lossy().into_owned();
                    if !is_protected_agent_path(&sub_str) {
                        bytes += measure_path(&sub_str, tree);
                        modified = modified.max(newest_mtime(sub, 2));
                        action_paths.push(sub_str);
                    }
                }
                if bytes == 0 {
                    continue;
                }

                let meta = peek_jsonl_metadata(&file);
                let project_path = meta.cwd.or_else(|| decoded_fallback.clone());
                let project_exists = project_path.as_deref().map(path_exists);
                let title = meta.title.unwrap_or_else(|| {
                    format!(
                        "{} · {}",
                        project_path
                            .as_deref()
                            .map(short_project_name)
                            .unwrap_or_else(|| encoded_name.clone()),
                        short_id(&stem)
                    )
                });
                let is_active = is_recently_modified(modified, now);
                let id = make_id(AgentKind::ClaudeCode, "session", &file_str);
                let action = trash_paths_action(&action_paths);
                let reason = session_reason(AgentKind::ClaudeCode, project_exists);
                let item = ReclaimItem::new(
                    id.clone(),
                    title.clone(),
                    Some(file_str),
                    bytes,
                    Some(bytes),
                    Tier::Yours,
                    action,
                    None,
                    reason,
                    false,
                );
                out.push(AgentSessionEntry {
                    id,
                    agent: AgentKind::ClaudeCode,
                    entry_kind: SessionEntryKind::Session,
                    title,
                    subtitle: None,
                    project_path,
                    project_exists,
                    bytes,
                    companion_bytes: 0,
                    modified,
                    is_active,
                    item,
                    slim_item: None,
                });
            }
        }
    }

    // 2. Companion bloat folders inside ~/.claude
    let companions: &[(&str, &str, &str, Tier)] = &[
        (
            "file-history",
            "Claude Code 文件编辑快照 (file-history)",
            "Claude Code file edit snapshots (file-history)",
            Tier::Regenerable,
        ),
        (
            "session-env",
            "Claude Code 会话环境缓存 (session-env)",
            "Claude Code session environment cache (session-env)",
            Tier::Regenerable,
        ),
        (
            "paste-cache",
            "Claude Code 剪贴板粘贴缓存 (paste-cache)",
            "Claude Code paste cache",
            Tier::Regenerable,
        ),
        (
            "debug",
            "Claude Code 调试日志 (debug)",
            "Claude Code debug logs",
            Tier::Regenerable,
        ),
        (
            "shell-snapshots",
            "Claude Code Shell 快照 (shell-snapshots)",
            "Claude Code shell snapshots",
            Tier::Regenerable,
        ),
        (
            "cache",
            "Claude Code 临时缓存 (cache)",
            "Claude Code cache",
            Tier::Regenerable,
        ),
        (
            "backups",
            "Claude Code 配置自动备份 (backups)",
            "Claude Code automatic backups",
            Tier::Yours,
        ),
    ];
    for &(dir_name, zh, en, tier) in companions {
        push_companion_dir(
            AgentKind::ClaudeCode,
            &format!("{root}/{dir_name}"),
            l(zh, en),
            tier,
            tree,
            now,
            out,
        );
    }
}

fn scan_codex(home: &str, tree: Option<&ScanTree>, now: f64, out: &mut Vec<AgentSessionEntry>) {
    let root = format!("{home}/.codex");
    if !Path::new(&root).is_dir() {
        return;
    }

    // 1. Active & archived JSONL sessions
    for (sub, archived) in [("sessions", false), ("archived_sessions", true)] {
        let dir = format!("{root}/{sub}");
        let mut files = Vec::new();
        collect_files_with_ext(Path::new(&dir), &["jsonl", "json"], 4, &mut files);
        for file in files {
            let file_str = file.to_string_lossy().into_owned();
            if is_protected_agent_path(&file_str) {
                continue;
            }
            let bytes = measure_path(&file_str, tree);
            if bytes == 0 {
                continue;
            }
            let modified = file_mtime(&file);
            let meta = peek_jsonl_metadata(&file);
            let project_path = meta.cwd;
            let project_exists = project_path.as_deref().map(path_exists);
            let stem = file
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("session");
            let title = meta.title.unwrap_or_else(|| {
                if archived {
                    l(
                        &format!("已归档会话 · {}", short_id(stem)),
                        &format!("Archived session · {}", short_id(stem)),
                    )
                } else {
                    format!("Codex · {}", short_id(stem))
                }
            });
            let is_active = !archived && is_recently_modified(modified, now);
            let id = make_id(AgentKind::Codex, "session", &file_str);
            let reason = session_reason(AgentKind::Codex, project_exists);
            let item = ReclaimItem::new(
                id.clone(),
                title.clone(),
                Some(file_str),
                bytes,
                Some(bytes),
                Tier::Yours,
                ReclaimAction::Trash {
                    path: file.to_string_lossy().into_owned(),
                },
                None,
                reason,
                false,
            );
            out.push(AgentSessionEntry {
                id,
                agent: AgentKind::Codex,
                entry_kind: SessionEntryKind::Session,
                title,
                subtitle: archived.then(|| l("已归档会话", "Archived session")),
                project_path,
                project_exists,
                bytes,
                companion_bytes: 0,
                modified,
                is_active,
                item,
                slim_item: None,
            });
        }
    }

    // 2. Companion bloat dirs
    let companions: &[(&str, &str, &str, Tier)] = &[
        (
            "log",
            "Codex 运行日志 (log)",
            "Codex runtime logs",
            Tier::Regenerable,
        ),
        (
            ".tmp",
            "Codex 临时工作目录 (.tmp)",
            "Codex temporary directory (.tmp)",
            Tier::Regenerable,
        ),
        (
            "attachments",
            "Codex 会话附件 (attachments)",
            "Codex session attachments",
            Tier::Yours,
        ),
    ];
    for &(dir_name, zh, en, tier) in companions {
        push_companion_dir(
            AgentKind::Codex,
            &format!("{root}/{dir_name}"),
            l(zh, en),
            tier,
            tree,
            now,
            out,
        );
    }

    // 3. Stale `..codex-global-state.json.tmp-*` orphan temp files in ~/.codex/
    if let Ok(rd) = std::fs::read_dir(&root) {
        let mut tmp_paths = Vec::new();
        let mut tmp_bytes = 0u64;
        let mut newest = 0.0f64;
        for ent in rd.flatten() {
            let name = ent.file_name().to_string_lossy().into_owned();
            if name.starts_with("..codex-global-state.json.tmp-") {
                let p = ent.path();
                if p.is_file() {
                    let s = p.to_string_lossy().into_owned();
                    if !is_protected_agent_path(&s) {
                        tmp_bytes += measure_path(&s, tree);
                        newest = newest.max(file_mtime(&p));
                        tmp_paths.push(s);
                    }
                }
            }
        }
        if !tmp_paths.is_empty() && tmp_bytes >= MIN_COMPANION_BYTES {
            let count = tmp_paths.len();
            let title = l(
                &format!("Codex 残留临时状态文件 ({count} 个)"),
                &format!("Codex stale temp state files ({count})"),
            );
            let id = make_id(AgentKind::Codex, "companion", &format!("{root}/tmp-state"));
            let is_active = is_recently_modified(newest, now);
            let item = ReclaimItem::new(
                id.clone(),
                title.clone(),
                Some(root.clone()),
                tmp_bytes,
                Some(tmp_bytes),
                Tier::Regenerable,
                trash_paths_action(&tmp_paths),
                None,
                l(
                    "原子写入留下的过期临时文件，可安全移入废纸篓",
                    "Stale temp files from atomic writes; safe to move to Trash",
                ),
                false,
            );
            out.push(AgentSessionEntry {
                id,
                agent: AgentKind::Codex,
                entry_kind: SessionEntryKind::Companion,
                title,
                subtitle: Some(l("附属临时文件", "Companion temp files")),
                project_path: None,
                project_exists: None,
                bytes: tmp_bytes,
                companion_bytes: tmp_bytes,
                modified: newest,
                is_active,
                item,
                slim_item: None,
            });
        }
    }
}

fn scan_antigravity(
    home: &str,
    tree: Option<&ScanTree>,
    now: f64,
    out: &mut Vec<AgentSessionEntry>,
) {
    for (dir_name, flavor) in [
        ("antigravity-cli", "CLI"),
        ("antigravity", "App"),
        ("tmp", "Gemini CLI"),
    ] {
        let root = format!("{home}/.gemini/{dir_name}");
        if !Path::new(&root).is_dir() {
            continue;
        }
        if dir_name == "tmp" {
            push_companion_dir(
                AgentKind::Antigravity,
                &root,
                l(
                    "Gemini CLI 临时缓存 (~/.gemini/tmp)",
                    "Gemini CLI temp cache",
                ),
                Tier::Regenerable,
                tree,
                now,
                out,
            );
            continue;
        }

        // Load optional read-only title + workspace map from `conversation_summaries.db`.
        let summaries = load_antigravity_summaries(&format!("{root}/conversation_summaries.db"));

        // 1. Per-conversation brain directories: ~/.gemini/<flavor>/brain/<conv-id>
        let brain_dir = format!("{root}/brain");
        if let Ok(rd) = std::fs::read_dir(&brain_dir) {
            for ent in rd.flatten() {
                let conv_dir = ent.path();
                if !conv_dir.is_dir() {
                    continue;
                }
                let conv_id = ent.file_name().to_string_lossy().into_owned();
                if conv_id.starts_with('.') {
                    continue;
                }
                let conv_dir_str = conv_dir.to_string_lossy().into_owned();
                if is_protected_agent_path(&conv_dir_str) {
                    continue;
                }

                let mut action_paths = vec![conv_dir_str.clone()];
                let mut total_bytes = measure_path(&conv_dir_str, tree);
                let mut modified = newest_mtime(&conv_dir, 3);

                // Include matching serialized conversation & annotation files if present (single stat).
                for (subdir, ext) in [("conversations", "pb"), ("annotations", "pbtxt")] {
                    let sibling = format!("{root}/{subdir}/{conv_id}.{ext}");
                    if let Ok(md) = std::fs::symlink_metadata(&sibling)
                        && !md.file_type().is_symlink()
                        && md.is_file()
                        && !is_protected_agent_path(&sibling)
                    {
                        let allocated = md.blocks().saturating_mul(512);
                        total_bytes += if allocated > 0 { allocated } else { md.len() };
                        let m = md
                            .modified()
                            .ok()
                            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                            .map_or(0.0, |d| d.as_secs_f64());
                        modified = modified.max(m);
                        action_paths.push(sibling);
                    }
                }
                if total_bytes == 0 {
                    continue;
                }

                // Measure separable companion bloat inside this conversation (uploads, scratch, task logs)
                let mut slim_paths = Vec::new();
                let mut slim_bytes = 0u64;
                for sub in [".user_uploaded", "scratch", ".system_generated/tasks"] {
                    let sub_path = format!("{conv_dir_str}/{sub}");
                    if Path::new(&sub_path).exists() && !is_protected_agent_path(&sub_path) {
                        let b = measure_path(&sub_path, tree);
                        if b > 0 {
                            slim_bytes += b;
                            slim_paths.push(sub_path);
                        }
                    }
                }

                let summary = summaries.get(&conv_id);
                let meta = if summary.is_some_and(|s| s.title.is_some() && s.workspace.is_some()) {
                    JsonlMeta::default()
                } else {
                    let transcript = conv_dir.join(".system_generated/logs/transcript.jsonl");
                    if transcript.is_file() {
                        peek_jsonl_metadata(&transcript)
                    } else {
                        JsonlMeta::default()
                    }
                };
                let project_path = summary.and_then(|s| s.workspace.clone()).or(meta.cwd);
                let project_exists = project_path.as_deref().map(path_exists);
                let title = summary
                    .and_then(|s| s.title.clone())
                    .or(meta.title)
                    .unwrap_or_else(|| format!("Antigravity {flavor} · {}", short_id(&conv_id)));
                let is_active = summary.is_some_and(|s| s.not_fully_idle)
                    || is_recently_modified(modified, now);
                let id = make_id(AgentKind::Antigravity, "session", &conv_dir_str);
                let reason = session_reason(AgentKind::Antigravity, project_exists);
                let item = ReclaimItem::new(
                    id.clone(),
                    title.clone(),
                    Some(conv_dir_str.clone()),
                    total_bytes,
                    Some(total_bytes),
                    Tier::Yours,
                    trash_paths_action(&action_paths),
                    None,
                    reason,
                    false,
                );

                let slim_item = if !slim_paths.is_empty() && slim_bytes >= SLIM_COMPANION_MIN_BYTES
                {
                    let slim_id = make_id(AgentKind::Antigravity, "slim", &conv_dir_str);
                    Some(ReclaimItem::new(
                        slim_id,
                        l(
                            &format!("{title}（仅清截图/临时文件）"),
                            &format!("{title} (uploads & scratch only)"),
                        ),
                        Some(conv_dir_str),
                        slim_bytes,
                        Some(slim_bytes),
                        Tier::Regenerable,
                        trash_paths_action(&slim_paths),
                        None,
                        l(
                            "仅清理上传附件、临时草稿和后台任务日志，保留完整对话记录",
                            "Removes uploads, scratch files, and task logs while keeping the transcript",
                        ),
                        false,
                    ))
                } else {
                    None
                };

                out.push(AgentSessionEntry {
                    id,
                    agent: AgentKind::Antigravity,
                    entry_kind: SessionEntryKind::Session,
                    title,
                    subtitle: Some(format!("Antigravity {flavor}")),
                    project_path,
                    project_exists,
                    bytes: total_bytes,
                    companion_bytes: slim_bytes,
                    modified,
                    is_active,
                    item,
                    slim_item,
                });
            }
        }

        // 2. Top-level companion caches & logs
        for (sub, zh, en) in [
            ("cache", "缓存", "cache"),
            ("crashes", "崩溃转储", "crash dumps"),
            ("log", "运行日志", "logs"),
        ] {
            push_companion_dir(
                AgentKind::Antigravity,
                &format!("{root}/{sub}"),
                l(
                    &format!("Antigravity {flavor} {zh} ({sub})"),
                    &format!("Antigravity {flavor} {en} ({sub})"),
                ),
                Tier::Regenerable,
                tree,
                now,
                out,
            );
        }
    }
}

struct AntigravitySummary {
    title: Option<String>,
    workspace: Option<String>,
    not_fully_idle: bool,
}

fn load_antigravity_summaries(db_path: &str) -> HashMap<String, AntigravitySummary> {
    let mut map = HashMap::new();
    if !Path::new(db_path).is_file() {
        return map;
    }
    let flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let Ok(conn) = rusqlite::Connection::open_with_flags(db_path, flags) else {
        return map;
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(200));
    let Ok(mut stmt) = conn.prepare(
        "SELECT conversation_id, title, workspace_uris, not_fully_idle FROM conversation_summaries",
    ) else {
        return map;
    };
    let Ok(rows) = stmt.query_map([], |row| {
        let id: String = row.get(0)?;
        let title: String = row.get::<_, Option<String>>(1)?.unwrap_or_default();
        let uris: String = row.get::<_, Option<String>>(2)?.unwrap_or_default();
        let active: bool = row.get::<_, Option<i64>>(3)?.unwrap_or(0) != 0;
        Ok((id, title, uris, active))
    }) else {
        return map;
    };
    for (id, title, uris, not_fully_idle) in rows.flatten() {
        let clean_t = clean_title(&title);
        let workspace = parse_first_workspace_uri(&uris);
        map.insert(
            id,
            AntigravitySummary {
                title: (!clean_t.is_empty()).then_some(clean_t),
                workspace,
                not_fully_idle,
            },
        );
    }
    map
}

fn parse_first_workspace_uri(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // Try JSON array of URIs/paths first (e.g. `["file:///Users/..."]` or `["/Users/..."]`)
    if trimmed.starts_with('[')
        && let Ok(arr) = serde_json::from_str::<Vec<String>>(trimmed)
    {
        for item in arr {
            if let Some(p) = uri_to_local_path(&item) {
                return Some(p);
            }
        }
    }
    for part in trimmed.split([',', '\n', ' ']) {
        if let Some(p) = uri_to_local_path(part.trim_matches('"')) {
            return Some(p);
        }
    }
    None
}

fn uri_to_local_path(s: &str) -> Option<String> {
    let s = s.trim();
    if let Some(stripped) = s.strip_prefix("file://") {
        let decoded = percent_decode(stripped);
        if decoded.starts_with('/') {
            return Some(decoded);
        }
    } else if s.starts_with('/') {
        return Some(s.to_string());
    }
    None
}

fn scan_omp(home: &str, tree: Option<&ScanTree>, now: f64, out: &mut Vec<AgentSessionEntry>) {
    let root = format!("{home}/.omp");
    if !Path::new(&root).is_dir() {
        return;
    }

    // 1. Conversation sessions under ~/.omp/agent/sessions/<encoded-cwd>/*.jsonl
    //    (each session may also have a sibling `<stem>/` folder holding bash/tool output logs)
    let sessions_dir = format!("{root}/agent/sessions");
    if let Ok(proj_entries) = std::fs::read_dir(&sessions_dir) {
        for proj_ent in proj_entries.flatten() {
            let proj_path = proj_ent.path();
            if !proj_path.is_dir() {
                continue;
            }
            let encoded_name = proj_ent.file_name().to_string_lossy().into_owned();
            let decoded_fallback = decode_omp_project_dir(&encoded_name, home);

            let Ok(files) = std::fs::read_dir(&proj_path) else {
                continue;
            };
            let mut subdirs: HashMap<String, PathBuf> = HashMap::new();
            let mut jsonls: Vec<PathBuf> = Vec::new();
            for f in files.flatten() {
                let p = f.path();
                if p.is_dir() {
                    if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                        subdirs.insert(name.to_string(), p);
                    }
                } else if p.extension().and_then(|e| e.to_str()) == Some("jsonl") {
                    jsonls.push(p);
                }
            }

            for file in jsonls {
                let file_str = file.to_string_lossy().into_owned();
                if is_protected_agent_path(&file_str) {
                    continue;
                }
                let stem = file
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("session")
                    .to_string();
                let mut action_paths = vec![file_str.clone()];
                let mut total_bytes = measure_path(&file_str, tree);
                let mut modified = file_mtime(&file);
                let mut companion_bytes = 0u64;
                let mut companion_dir: Option<String> = None;

                if let Some(sub) = subdirs.get(&stem) {
                    let sub_str = sub.to_string_lossy().into_owned();
                    if !is_protected_agent_path(&sub_str) {
                        let sub_bytes = measure_path(&sub_str, tree);
                        total_bytes += sub_bytes;
                        companion_bytes = sub_bytes;
                        modified = modified.max(newest_mtime(sub, 2));
                        action_paths.push(sub_str.clone());
                        if sub_bytes >= SLIM_COMPANION_MIN_BYTES {
                            companion_dir = Some(sub_str);
                        }
                    }
                }
                if total_bytes == 0 {
                    continue;
                }

                let meta = peek_jsonl_metadata(&file);
                let project_path = meta.cwd.or_else(|| decoded_fallback.clone());
                let project_exists = project_path.as_deref().map(path_exists);
                let title = meta.title.unwrap_or_else(|| {
                    format!(
                        "{} · {}",
                        project_path
                            .as_deref()
                            .map(short_project_name)
                            .unwrap_or_else(|| encoded_name.clone()),
                        short_id(&stem)
                    )
                });
                let is_active = is_recently_modified(modified, now);
                let id = make_id(AgentKind::Omp, "session", &file_str);
                let reason = session_reason(AgentKind::Omp, project_exists);
                let item = ReclaimItem::new(
                    id.clone(),
                    title.clone(),
                    Some(file_str.clone()),
                    total_bytes,
                    Some(total_bytes),
                    Tier::Yours,
                    trash_paths_action(&action_paths),
                    None,
                    reason,
                    false,
                );
                let slim_item = companion_dir.map(|dir_str| {
                    let slim_id = make_id(AgentKind::Omp, "slim", &dir_str);
                    ReclaimItem::new(
                        slim_id,
                        l(
                            &format!("{title}（仅清工具输出日志）"),
                            &format!("{title} (tool output logs only)"),
                        ),
                        Some(dir_str.clone()),
                        companion_bytes,
                        Some(companion_bytes),
                        Tier::Regenerable,
                        ReclaimAction::Trash { path: dir_str },
                        None,
                        l(
                            "仅清理该会话的 bash/工具输出日志目录，保留完整对话记录",
                            "Removes bash/tool output logs while keeping the session transcript",
                        ),
                        false,
                    )
                });
                out.push(AgentSessionEntry {
                    id,
                    agent: AgentKind::Omp,
                    entry_kind: SessionEntryKind::Session,
                    title,
                    subtitle: None,
                    project_path,
                    project_exists,
                    bytes: total_bytes,
                    companion_bytes,
                    modified,
                    is_active,
                    item,
                    slim_item,
                });
            }
        }
    }

    // 2. Companion bloat directories under ~/.omp
    let companions: &[(&str, &str, &str, Tier)] = &[
        (
            "agent/blobs",
            "OMP 会话二进制附件缓存 (agent/blobs)",
            "OMP session blobs cache (agent/blobs)",
            Tier::Regenerable,
        ),
        (
            "logs",
            "OMP 运行日志 (logs)",
            "OMP runtime logs",
            Tier::Regenerable,
        ),
        (
            "debug",
            "OMP 调试转储 (debug)",
            "OMP debug dumps",
            Tier::Regenerable,
        ),
        ("cache", "OMP 缓存 (cache)", "OMP cache", Tier::Regenerable),
        (
            "agent/cache",
            "OMP Agent 缓存 (agent/cache)",
            "OMP agent cache",
            Tier::Regenerable,
        ),
        (
            "agent/custom-session-files",
            "OMP 自定义会话附件 (custom-session-files)",
            "OMP custom session files",
            Tier::Yours,
        ),
        (
            "wt",
            "OMP 临时工作树 (wt)",
            "OMP temporary worktrees (wt)",
            Tier::Regenerable,
        ),
    ];
    for &(sub, zh, en, tier) in companions {
        push_companion_dir(
            AgentKind::Omp,
            &format!("{root}/{sub}"),
            l(zh, en),
            tier,
            tree,
            now,
            out,
        );
    }
}

/// Decodes an OMP session folder name such as `-Repositories-github-foo`, `-.herdr-worktrees-bar`,
/// or `--private-tmp--` back into a local filesystem path.
fn decode_omp_project_dir(encoded: &str, home: &str) -> Option<String> {
    if let Some(decoded) = decode_claude_project_dir(encoded, home) {
        return Some(decoded);
    }
    let trimmed = encoded.trim_matches('-');
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "private-tmp" {
        return Some("/private/tmp".into());
    }
    if let Some(rest) = trimmed.strip_prefix("private-tmp-") {
        return Some(format!("/private/tmp/{rest}"));
    }
    if let Some(resolved) = resolve_hyphen_segments(Path::new(home), trimmed) {
        return Some(resolved);
    }
    Some(format!("{home}/{}", trimmed.replace('-', "/")))
}

fn scan_pi(home: &str, _tree: Option<&ScanTree>, now: f64, out: &mut Vec<AgentSessionEntry>) {
    let root = format!("{home}/.pi/agent");
    if !Path::new(&root).is_dir() {
        return;
    }

    let mut decoded_parent_cache: HashMap<String, Option<String>> = HashMap::new();
    for (sub, ephemeral) in [("sessions", false), ("ephemeral-sessions", true)] {
        let dir = format!("{root}/{sub}");
        let mut files = Vec::new();
        collect_files_with_ext(Path::new(&dir), &["jsonl", "json"], 3, &mut files);
        for file in files {
            let file_str = file.to_string_lossy().into_owned();
            if is_protected_agent_path(&file_str) {
                continue;
            }
            let Ok(md) = std::fs::symlink_metadata(&file) else {
                continue;
            };
            if md.file_type().is_symlink() || !md.is_file() {
                continue;
            }
            let allocated = md.blocks().saturating_mul(512);
            let bytes = if allocated > 0 { allocated } else { md.len() };
            if bytes == 0 {
                continue;
            }
            let modified = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0.0, |d| d.as_secs_f64());
            let meta = peek_jsonl_metadata(&file);
            let project_path = meta.cwd.or_else(|| {
                let parent_name = file.parent()?.file_name()?.to_str()?;
                if let Some(cached) = decoded_parent_cache.get(parent_name) {
                    return cached.clone();
                }
                let decoded = decode_claude_project_dir(parent_name, home);
                decoded_parent_cache.insert(parent_name.to_string(), decoded.clone());
                decoded
            });
            let project_exists = project_path.as_deref().map(path_exists);
            let stem = file
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("session");
            let title = meta
                .title
                .unwrap_or_else(|| format!("Pi · {}", short_id(stem)));
            let is_active = is_recently_modified(modified, now);
            let id = make_id(AgentKind::Pi, "session", &file_str);
            let item = ReclaimItem::new(
                id.clone(),
                title.clone(),
                Some(file_str.clone()),
                bytes,
                Some(bytes),
                if ephemeral {
                    Tier::Regenerable
                } else {
                    Tier::Yours
                },
                ReclaimAction::Trash { path: file_str },
                None,
                session_reason(AgentKind::Pi, project_exists),
                false,
            );
            out.push(AgentSessionEntry {
                id,
                agent: AgentKind::Pi,
                entry_kind: if ephemeral {
                    SessionEntryKind::Companion
                } else {
                    SessionEntryKind::Session
                },
                title,
                subtitle: ephemeral.then(|| l("临时会话", "Ephemeral session")),
                project_path,
                project_exists,
                bytes,
                companion_bytes: if ephemeral { bytes } else { 0 },
                modified,
                is_active,
                item,
                slim_item: None,
            });
        }
    }
}

fn scan_opencode(home: &str, tree: Option<&ScanTree>, now: f64, out: &mut Vec<AgentSessionEntry>) {
    let root = format!("{home}/.local/share/opencode");
    if !Path::new(&root).is_dir() {
        return;
    }

    // Companion directories (safe to reclaim; never touches opencode.db / auth.json / account.json)
    let companions: &[(&str, &str, &str, Tier)] = &[
        (
            "snapshot",
            "OpenCode 文件快照 (snapshot)",
            "OpenCode file snapshots",
            Tier::Regenerable,
        ),
        (
            "storage/session_diff",
            "OpenCode 会话变更记录 (session_diff)",
            "OpenCode session diffs",
            Tier::Yours,
        ),
        (
            "tool-output",
            "OpenCode 工具输出缓存 (tool-output)",
            "OpenCode tool output cache",
            Tier::Regenerable,
        ),
        (
            "log",
            "OpenCode 运行日志 (log)",
            "OpenCode logs",
            Tier::Regenerable,
        ),
    ];
    for &(sub, zh, en, tier) in companions {
        push_companion_dir(
            AgentKind::OpenCode,
            &format!("{root}/{sub}"),
            l(zh, en),
            tier,
            tree,
            now,
            out,
        );
    }
}

fn scan_vscode_task_agent(
    home: &str,
    agent: AgentKind,
    ext_id: &str,
    tree: Option<&ScanTree>,
    now: f64,
    out: &mut Vec<AgentSessionEntry>,
) {
    let tasks_dir =
        format!("{home}/Library/Application Support/Code/User/globalStorage/{ext_id}/tasks");
    let Ok(rd) = std::fs::read_dir(&tasks_dir) else {
        return;
    };
    for ent in rd.flatten() {
        let dir = ent.path();
        if !dir.is_dir() {
            continue;
        }
        let dir_str = dir.to_string_lossy().into_owned();
        if is_protected_agent_path(&dir_str) {
            continue;
        }
        let bytes = measure_path(&dir_str, tree);
        if bytes == 0 {
            continue;
        }
        let modified = newest_mtime(&dir, 2);
        let task_id = ent.file_name().to_string_lossy().into_owned();
        let meta = peek_jsonl_metadata(&dir.join("ui_messages.json"));
        let title = meta
            .title
            .unwrap_or_else(|| format!("{} · {}", agent.title(), short_id(&task_id)));
        let is_active = is_recently_modified(modified, now);
        let id = make_id(agent, "session", &dir_str);
        let item = ReclaimItem::new(
            id.clone(),
            title.clone(),
            Some(dir_str.clone()),
            bytes,
            Some(bytes),
            Tier::Yours,
            ReclaimAction::Trash { path: dir_str },
            None,
            session_reason(agent, None),
            false,
        );
        out.push(AgentSessionEntry {
            id,
            agent,
            entry_kind: SessionEntryKind::Session,
            title,
            subtitle: None,
            project_path: meta.cwd,
            project_exists: None,
            bytes,
            companion_bytes: 0,
            modified,
            is_active,
            item,
            slim_item: None,
        });
    }
}

fn scan_ide_workspace_storage(
    home: &str,
    agent: AgentKind,
    app_support_name: &str,
    tree: Option<&ScanTree>,
    now: f64,
    out: &mut Vec<AgentSessionEntry>,
) {
    let ws_root =
        format!("{home}/Library/Application Support/{app_support_name}/User/workspaceStorage");
    let Ok(rd) = std::fs::read_dir(&ws_root) else {
        return;
    };
    for ent in rd.flatten() {
        let dir = ent.path();
        if !dir.is_dir() {
            continue;
        }
        let dir_str = dir.to_string_lossy().into_owned();
        if is_protected_agent_path(&dir_str) {
            continue;
        }
        let bytes = measure_path(&dir_str, tree);
        if bytes < MIN_COMPANION_BYTES {
            continue;
        }
        let modified = newest_mtime(&dir, 2);
        let project_path = read_vscode_workspace_folder(&dir.join("workspace.json"));
        let project_exists = project_path.as_deref().map(path_exists);
        let hash = ent.file_name().to_string_lossy().into_owned();
        let title = match &project_path {
            Some(p) => format!("{} · {}", agent.title(), short_project_name(p)),
            None => format!("{} Workspace · {}", agent.title(), short_id(&hash)),
        };
        let is_active = is_recently_modified(modified, now);
        let id = make_id(agent, "session", &dir_str);
        let item = ReclaimItem::new(
            id.clone(),
            title.clone(),
            Some(dir_str.clone()),
            bytes,
            Some(bytes),
            Tier::Yours,
            ReclaimAction::Trash { path: dir_str },
            None,
            session_reason(agent, project_exists),
            false,
        );
        out.push(AgentSessionEntry {
            id,
            agent,
            entry_kind: SessionEntryKind::Session,
            title,
            subtitle: Some(l("工作区会话与状态库", "Workspace sessions & state")),
            project_path,
            project_exists,
            bytes,
            companion_bytes: 0,
            modified,
            is_active,
            item,
            slim_item: None,
        });
    }
}

fn scan_zed(home: &str, tree: Option<&ScanTree>, now: f64, out: &mut Vec<AgentSessionEntry>) {
    let root = format!("{home}/Library/Application Support/Zed");
    if !Path::new(&root).is_dir() {
        return;
    }

    let threads_dir = format!("{root}/threads");
    if let Ok(rd) = std::fs::read_dir(&threads_dir) {
        for ent in rd.flatten() {
            let p = ent.path();
            let s = p.to_string_lossy().into_owned();
            if is_protected_agent_path(&s) {
                continue;
            }
            let bytes = measure_path(&s, tree);
            if bytes == 0 {
                continue;
            }
            let modified = newest_mtime(&p, 2);
            let name = ent.file_name().to_string_lossy().into_owned();
            let title = format!("Zed Thread · {}", short_id(&name));
            let is_active = is_recently_modified(modified, now);
            let id = make_id(AgentKind::Zed, "session", &s);
            let item = ReclaimItem::new(
                id.clone(),
                title.clone(),
                Some(s.clone()),
                bytes,
                Some(bytes),
                Tier::Yours,
                ReclaimAction::Trash { path: s },
                None,
                session_reason(AgentKind::Zed, None),
                false,
            );
            out.push(AgentSessionEntry {
                id,
                agent: AgentKind::Zed,
                entry_kind: SessionEntryKind::Session,
                title,
                subtitle: None,
                project_path: None,
                project_exists: None,
                bytes,
                companion_bytes: 0,
                modified,
                is_active,
                item,
                slim_item: None,
            });
        }
    }

    push_companion_dir(
        AgentKind::Zed,
        &format!("{root}/hang_traces"),
        l("Zed 卡顿诊断日志 (hang_traces)", "Zed hang traces"),
        Tier::Regenerable,
        tree,
        now,
        out,
    );
}

// ---------------------------------------------------------------------------
// Companion & metadata helpers
// ---------------------------------------------------------------------------

fn push_companion_dir(
    agent: AgentKind,
    dir: &str,
    title: String,
    tier: Tier,
    tree: Option<&ScanTree>,
    now: f64,
    out: &mut Vec<AgentSessionEntry>,
) {
    let p = Path::new(dir);
    if !p.is_dir() || is_protected_agent_path(dir) {
        return;
    }
    let bytes = measure_path(dir, tree);
    if bytes < MIN_COMPANION_BYTES {
        return;
    }
    let modified = newest_mtime(p, 2);
    let is_active = is_recently_modified(modified, now);
    let id = make_id(agent, "companion", dir);
    let reason = l(
        "工具附属缓存/快照/日志，清理不影响对话记录和配置",
        "Auxiliary cache, snapshot, or logs; safe without losing settings",
    );
    let item = ReclaimItem::new(
        id.clone(),
        title.clone(),
        Some(dir.to_string()),
        bytes,
        Some(bytes),
        tier,
        ReclaimAction::Trash {
            path: dir.to_string(),
        },
        None,
        reason,
        false,
    );
    out.push(AgentSessionEntry {
        id,
        agent,
        entry_kind: SessionEntryKind::Companion,
        title,
        subtitle: Some(l("附属瘦身项", "Companion bloat")),
        project_path: None,
        project_exists: None,
        bytes,
        companion_bytes: bytes,
        modified,
        is_active,
        item,
        slim_item: None,
    });
}

#[derive(Default)]
struct JsonlMeta {
    cwd: Option<String>,
    title: Option<String>,
}

/// Fast, bounded peek (at most 24 KB) into a JSONL or JSON transcript to extract `cwd` and a
/// human-readable first user prompt title without ever loading huge transcripts into memory.
fn peek_jsonl_metadata(path: &Path) -> JsonlMeta {
    let Ok(mut f) = std::fs::File::open(path) else {
        return JsonlMeta::default();
    };
    let mut buf = Vec::with_capacity(24 * 1024);
    if f.by_ref().take(24 * 1024).read_to_end(&mut buf).is_err() {
        return JsonlMeta::default();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut meta = JsonlMeta::default();

    // 1. Extract cwd / workspace path if present
    for key in [
        "\"cwd\":\"",
        "\"cwd\": \"",
        "\"workspace\":\"",
        "\"projectPath\":\"",
    ] {
        if let Some(rest) = text.split(key).nth(1)
            && let Some(val) = extract_json_string(rest)
            && val.starts_with('/')
        {
            meta.cwd = Some(val);
            break;
        }
    }

    // 2. Try parsing JSONL lines for the first real user message
    for line in text.lines().take(32) {
        let trimmed = line.trim();
        if !trimmed.starts_with('{') {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };
        if meta.cwd.is_none()
            && let Some(cwd) = find_cwd_in_value(&val)
        {
            meta.cwd = Some(cwd);
        }
        // Prefer explicit session title metadata (e.g. OMP `{"type":"title"|"session","title":"..."}`).
        if meta.title.is_none()
            && matches!(
                val.get("type").and_then(|t| t.as_str()),
                Some("title" | "session")
            )
            && let Some(t) = val.get("title").and_then(|v| v.as_str())
        {
            let cleaned = clean_title(t);
            if !cleaned.is_empty() {
                meta.title = Some(cleaned);
            }
        }
        if meta.title.is_none()
            && let Some(prompt) = find_user_prompt_in_value(&val)
        {
            meta.title = Some(clean_title(&prompt));
        }
        if meta.cwd.is_some() && meta.title.is_some() {
            break;
        }
    }

    // Fallback for plain JSON arrays (e.g. Cline `ui_messages.json`)
    if meta.title.is_none()
        && let Some(rest) = text.split("\"text\":\"").nth(1)
        && let Some(s) = extract_json_string(rest)
    {
        let cleaned = clean_title(&s);
        if !cleaned.is_empty() {
            meta.title = Some(cleaned);
        }
    }

    meta
}

fn find_cwd_in_value(val: &serde_json::Value) -> Option<String> {
    for key in ["cwd", "workingDirectory", "workspace"] {
        if let Some(s) = val.get(key).and_then(|v| v.as_str())
            && s.starts_with('/')
        {
            return Some(s.to_string());
        }
    }
    if let Some(payload) = val.get("payload")
        && let Some(s) = payload.get("cwd").and_then(|v| v.as_str())
        && s.starts_with('/')
    {
        return Some(s.to_string());
    }
    None
}

fn find_user_prompt_in_value(val: &serde_json::Value) -> Option<String> {
    let role = val
        .get("role")
        .or_else(|| val.get("type"))
        .or_else(|| val.get("message").and_then(|m| m.get("role")))
        .or_else(|| val.get("payload").and_then(|p| p.get("role")))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let is_user = matches!(role, "user" | "human" | "USER_REQUEST");
    if !is_user {
        // Also check Codex `event_msg` with `user_message`
        let is_codex_user = val
            .get("payload")
            .and_then(|p| p.get("type"))
            .and_then(|t| t.as_str())
            == Some("user_message");
        if !is_codex_user {
            return None;
        }
    }

    let candidates = [
        val.get("content"),
        val.get("text"),
        val.get("message").and_then(|m| m.get("content")),
        val.get("payload").and_then(|p| p.get("message")),
        val.get("payload").and_then(|p| p.get("content")),
    ];
    for cand in candidates.into_iter().flatten() {
        if let Some(s) = extract_text_from_content(cand) {
            let trimmed = s.trim();
            if !trimmed.is_empty()
                && !trimmed.starts_with("<CONTEXT_SUMMARY>")
                && !trimmed.starts_with("<SYSTEM_MESSAGE>")
                && !trimmed.starts_with("<command-name>")
                && !trimmed.starts_with("Caveat:")
            {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn extract_text_from_content(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Array(arr) => {
            for item in arr {
                if let Some(s) = item.get("text").and_then(|t| t.as_str()) {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() && !trimmed.starts_with('<') {
                        return Some(trimmed.to_string());
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_json_string(rest: &str) -> Option<String> {
    let mut out = String::new();
    let mut escaped = false;
    for ch in rest.chars().take(256) {
        if escaped {
            match ch {
                'n' => out.push(' '),
                't' => out.push(' '),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                other => out.push(other),
            }
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            return Some(out);
        }
        out.push(ch);
    }
    None
}

fn is_pua_icon_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}'
    )
}

fn clean_title(raw: &str) -> String {
    let filtered: String = raw
        .chars()
        .map(|ch| {
            if ch == '\n' || ch == '\r' || ch == '\t' || is_pua_icon_char(ch) {
                ' '
            } else {
                ch
            }
        })
        .collect();
    let collapsed: String = filtered.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for (count, ch) in collapsed.chars().enumerate() {
        if count >= 72 {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

/// Decodes a Claude Code encoded project directory name like `-Users-alice-repo-foo`
/// back to `/Users/alice/repo/foo` when it matches a plausible path, or reconstructs it
/// deterministically so orphan detection works even after the project folder was deleted.
fn decode_claude_project_dir(encoded: &str, home: &str) -> Option<String> {
    let trimmed = encoded.trim_start_matches('-');
    if trimmed.is_empty() {
        return None;
    }
    let home_encoded = home
        .trim_start_matches('/')
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect::<String>();

    // Fast exact match for home dir itself
    if trimmed == home_encoded {
        return Some(home.to_string());
    }
    if let Some(rest) = trimmed.strip_prefix(&format!("{home_encoded}-")) {
        // Greedily resolve existing path segments under `home` (handles hyphenated folder names!)
        if let Some(resolved) = resolve_hyphen_segments(Path::new(home), rest) {
            return Some(resolved);
        }
        return Some(format!("{home}/{}", rest.replace('-', "/")));
    }
    if let Some(rest) = trimmed.strip_prefix("private-tmp-") {
        return Some(format!("/private/tmp/{rest}"));
    }
    if let Some(rest) = trimmed.strip_prefix("tmp-") {
        return Some(format!("/tmp/{rest}"));
    }
    None
}

/// Resolves a hyphen-joined relative path against real existing directories on disk,
/// preferring longer real directory names (e.g. `my-cool-app` instead of `my/cool/app`).
fn resolve_hyphen_segments(base: &Path, rest: &str) -> Option<String> {
    if rest.is_empty() {
        return Some(base.to_string_lossy().into_owned());
    }
    let exact = base.join(rest);
    if exact.exists() {
        return Some(exact.to_string_lossy().into_owned());
    }
    let Ok(rd) = std::fs::read_dir(base) else {
        return None;
    };
    let mut matches: Vec<(String, PathBuf)> = Vec::new();
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        let enc: String = name
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        if rest == enc {
            return Some(ent.path().to_string_lossy().into_owned());
        }
        if let Some(tail) = rest.strip_prefix(&format!("{enc}-")) {
            matches.push((tail.to_string(), ent.path()));
        }
    }
    // Try longest matched segment first
    matches.sort_by_key(|(tail, _)| tail.len());
    for (tail, child) in matches {
        if let Some(found) = resolve_hyphen_segments(&child, &tail) {
            return Some(found);
        }
    }
    None
}

fn read_vscode_workspace_folder(workspace_json: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(workspace_json).ok()?;
    let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
    let uri = val.get("folder").and_then(|v| v.as_str())?;
    let stripped = uri.strip_prefix("file://")?;
    Some(percent_decode(stripped))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn trash_paths_action(paths: &[String]) -> ReclaimAction {
    if paths.len() == 1 {
        ReclaimAction::Trash {
            path: paths[0].clone(),
        }
    } else {
        ReclaimAction::Compound {
            actions: paths
                .iter()
                .map(|p| ReclaimAction::Trash { path: p.clone() })
                .collect(),
        }
    }
}

fn session_reason(agent: AgentKind, project_exists: Option<bool>) -> String {
    match project_exists {
        Some(false) => l(
            &format!(
                "{} 孤儿会话：关联的项目目录已不存在，移入废纸篓可随时还原",
                agent.title()
            ),
            &format!(
                "{} orphan session: project folder no longer exists; recoverable from Trash",
                agent.title()
            ),
        ),
        _ => l(
            &format!("{} 本地会话记录，移入废纸篓可随时还原", agent.title()),
            &format!("{} local session; recoverable from Trash", agent.title()),
        ),
    }
}

fn make_id(agent: AgentKind, kind: &str, path: &str) -> String {
    format!("agent:{}:{}:{}", agent.id(), kind, path)
}

fn short_id(s: &str) -> String {
    s.strip_prefix("rollout-")
        .unwrap_or(s)
        .chars()
        .take(16)
        .collect::<String>()
}

pub fn short_project_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| fmt::tilde(path))
}

fn path_exists(p: &str) -> bool {
    Path::new(p).exists()
}

fn is_recently_modified(modified: f64, now: f64) -> bool {
    modified > 0.0 && (now - modified) < ACTIVE_WINDOW_SECS
}

fn file_mtime(path: &Path) -> f64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64())
}

fn newest_mtime(path: &Path, max_depth: usize) -> f64 {
    let mut best = file_mtime(path);
    if max_depth == 0 || !path.is_dir() {
        return best;
    }
    let Ok(rd) = std::fs::read_dir(path) else {
        return best;
    };
    for ent in rd.flatten().take(256) {
        let p = ent.path();
        if p.is_dir() {
            best = best.max(newest_mtime(&p, max_depth - 1));
        } else {
            best = best.max(file_mtime(&p));
        }
    }
    best
}

fn collect_files_with_ext(dir: &Path, exts: &[&str], max_depth: usize, out: &mut Vec<PathBuf>) {
    if !dir.is_dir() {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            if max_depth > 0 {
                collect_files_with_ext(&p, exts, max_depth - 1, out);
            }
        } else if let Some(ext) = p.extension().and_then(|e| e.to_str())
            && exts.iter().any(|e| ext.eq_ignore_ascii_case(e))
        {
            out.push(p);
        }
    }
}

fn measure_path(path: &str, tree: Option<&ScanTree>) -> u64 {
    if let Some(t) = tree
        && let Some(node) = t.find(path)
    {
        return t.size(node);
    }
    walk_size(Path::new(path), 0)
}

fn walk_size(path: &Path, depth: usize) -> u64 {
    if depth > 12 {
        return 0;
    }
    let Ok(md) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if md.file_type().is_symlink() {
        return 0;
    }
    if md.is_file() {
        let allocated = md.blocks().saturating_mul(512);
        return if allocated > 0 { allocated } else { md.len() };
    }
    if !md.is_dir() {
        return 0;
    }
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut sum = 0u64;
    for ent in rd.flatten() {
        sum = sum.saturating_add(walk_size(&ent.path(), depth + 1));
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_home(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "broom-agent-sessions-test-{tag}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp home");
        dir
    }

    #[test]
    fn whitelist_protects_configs_credentials_and_skills() {
        for p in [
            "/Users/alice/.claude/settings.json",
            "/Users/alice/.claude/CLAUDE.md",
            "/Users/alice/.claude/hooks/pre-commit.sh",
            "/Users/alice/.claude/plugins/foo",
            "/Users/alice/.codex/auth.json",
            "/Users/alice/.codex/config.toml",
            "/Users/alice/.gemini/antigravity-cli/antigravity-oauth-token",
            "/Users/alice/.gemini/skills/my-skill/SKILL.md",
            "/Users/alice/.local/share/opencode/auth.json",
            "/Users/alice/.local/share/opencode/opencode.db",
            "/Users/alice/.omp/agent/config.yml",
            "/Users/alice/.omp/agent/agent.db",
            "/Users/alice/.omp/agent/secret-placeholder.key",
            "/Users/alice/.omp/stats.db",
            "/Users/alice/.pi/agent/models.json",
        ] {
            assert!(is_protected_agent_path(p), "must protect {p}");
        }
        assert!(!is_protected_agent_path(
            "/Users/alice/.claude/projects/-Users-alice-demo/abc.jsonl"
        ));
        assert!(!is_protected_agent_path(
            "/Users/alice/.codex/sessions/2026/12/01/rollout-123.jsonl"
        ));
    }

    #[test]
    fn scans_claude_codex_antigravity_and_cursor_with_orphan_and_slim_detection() {
        let home = temp_home("multi");
        let home_str = home.to_string_lossy().into_owned();

        // Real existing project vs missing orphan project
        let live_proj = home.join("work/live-app");
        fs::create_dir_all(&live_proj).expect("live proj");
        let dead_proj = home.join("work/deleted-app");
        let live_proj_str = live_proj.to_string_lossy().into_owned();
        let dead_proj_str = dead_proj.to_string_lossy().into_owned();

        // 1. Claude Code session (pointing to dead_proj -> orphan)
        let claude_proj = home.join(".claude/projects/-tmp-deleted-app");
        fs::create_dir_all(&claude_proj).expect("claude dir");
        let claude_file = claude_proj.join("sess-1.jsonl");
        fs::write(
            &claude_file,
            format!(
                "{{\"type\":\"user\",\"cwd\":\"{dead_proj_str}\",\"message\":{{\"role\":\"user\",\"content\":\"Fix the CI pipeline\"}}}}\n"
            ),
        )
        .expect("write claude session");

        // Claude companion bloat (> 4 KB)
        let fh_dir = home.join(".claude/file-history");
        fs::create_dir_all(&fh_dir).expect("file-history");
        fs::write(fh_dir.join("snap.bin"), vec![b'a'; 8192]).expect("write snap");

        // 2. Codex session (pointing to live_proj)
        let codex_dir = home.join(".codex/sessions/2026/11/01");
        fs::create_dir_all(&codex_dir).expect("codex dir");
        fs::write(
            codex_dir.join("rollout-2026-11-01-abc.jsonl"),
            format!(
                "{{\"payload\":{{\"cwd\":\"{live_proj_str}\",\"type\":\"user_message\",\"message\":\"Refactor parser\"}}}}\n"
            ),
        )
        .expect("write codex session");

        // 3. Antigravity session with > 1 MB `.user_uploaded` (should emit `slim_item`)
        let agy_conv = home.join(".gemini/antigravity-cli/brain/conv-42");
        fs::create_dir_all(agy_conv.join(".system_generated/logs")).expect("agy logs");
        fs::create_dir_all(agy_conv.join(".user_uploaded")).expect("agy uploads");
        fs::write(
            agy_conv.join(".system_generated/logs/transcript.jsonl"),
            format!(
                "{{\"role\":\"user\",\"cwd\":\"{live_proj_str}\",\"content\":\"Design liquid glass UI\"}}\n"
            ),
        )
        .expect("write transcript");
        fs::write(
            agy_conv.join(".user_uploaded/big.png"),
            vec![0u8; 1_200_000],
        )
        .expect("write upload");

        // 4. OMP session with explicit title header & > 1 MB sibling tool logs
        let omp_proj = home.join(".omp/agent/sessions/-work-live-app");
        fs::create_dir_all(&omp_proj).expect("omp proj");
        let omp_stem = "2026-10-01T10-00-00-000Z_abc123";
        fs::write(
            omp_proj.join(format!("{omp_stem}.jsonl")),
            format!(
                "{{\"type\":\"title\",\"title\":\"Audit OMP session cleanup\"}}\n{{\"type\":\"session\",\"cwd\":\"{live_proj_str}\"}}\n"
            ),
        )
        .expect("write omp session");
        let omp_logs = omp_proj.join(omp_stem);
        fs::create_dir_all(&omp_logs).expect("omp logs");
        fs::write(omp_logs.join("1.bash-original.log"), vec![b'z'; 1_100_000])
            .expect("write omp tool log");

        // 5. Cursor workspaceStorage pointing to deleted project
        let cursor_ws =
            home.join("Library/Application Support/Cursor/User/workspaceStorage/hash99");
        fs::create_dir_all(&cursor_ws).expect("cursor ws");
        fs::write(
            cursor_ws.join("workspace.json"),
            format!("{{\"folder\":\"file://{dead_proj_str}\"}}"),
        )
        .expect("write workspace.json");
        fs::write(cursor_ws.join("state.vscdb"), vec![b'x'; 16_384]).expect("write vscdb");

        // Run with `now` far in the future so entries are not flagged active,
        // and verify active detection separately with `now = fmt::now()`.
        let future_now = fmt::now() + 7200.0;
        let report = scan_at(&home_str, None, future_now);

        assert!(report.session_count() >= 4, "expected >=4 sessions");
        assert!(report.orphan_count() >= 2, "expected >=2 orphan sessions");

        let claude = report
            .entries
            .iter()
            .find(|e| e.agent == AgentKind::ClaudeCode && e.entry_kind == SessionEntryKind::Session)
            .expect("claude session");
        assert_eq!(claude.title, "Fix the CI pipeline");
        assert!(claude.is_orphan());
        assert!(!claude.is_active);
        assert!(claude.item.action.is_trash_only());
        assert!(!claude.item.preselected);

        let agy = report
            .entries
            .iter()
            .find(|e| {
                e.agent == AgentKind::Antigravity && e.entry_kind == SessionEntryKind::Session
            })
            .expect("antigravity session");
        assert_eq!(agy.title, "Design liquid glass UI");
        assert_eq!(agy.project_exists, Some(true));
        assert!(agy.slim_item.is_some(), "expected separable slim_item");
        assert!(agy.companion_bytes >= 1_000_000);

        let omp = report
            .entries
            .iter()
            .find(|e| e.agent == AgentKind::Omp && e.entry_kind == SessionEntryKind::Session)
            .expect("omp session");
        assert_eq!(omp.title, "Audit OMP session cleanup");
        assert_eq!(
            clean_title("\u{F0611} OVAL: 改用原生编译器实现功能"),
            "OVAL: 改用原生编译器实现功能"
        );
        assert_eq!(omp.project_exists, Some(true));
        assert!(omp.slim_item.is_some(), "expected OMP tool-log slim_item");
        assert!(omp.companion_bytes >= 1_000_000);

        // Fresh scan at real `now` must lock recently written files as `is_active`.
        let live_report = scan_at(&home_str, None, fmt::now());
        assert!(live_report.active_count() >= 4);

        let _ = fs::remove_dir_all(&home);
    }
}
