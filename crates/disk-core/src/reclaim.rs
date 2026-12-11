//! Carries out reclaim items one by one, re-checking every safety rule right before acting, and
//! records what really happened in the journal.
//!
//! `BlockingProcess` is what a "force quit" consent is bound to: one process, even if macOS
//! reuses its PID.

use std::collections::HashSet;

use std::os::darwin::fs::MetadataExt as _;
use std::time::{Duration, Instant};

use objc2_foundation::{NSFileManager, NSString, NSURL};

use crate::fmt::{self, l};
use crate::model::{CommandTarget, ReclaimAction, ReclaimItem};
use crate::{
    foreign_db,
    guards::{self, Program},
    paths, privileged,
    shell::{self, ShellResult},
    store::{Store, Value},
    sys, volume,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Outcome {
    pub item: ReclaimItem,
    pub status: Status,
    pub freed: i64,
    pub message: String,
}

/// `Stopped`: the run was stopped while this item was being done, so part of it may be left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Done,
    Skipped,
    Failed,
    Stopped,
}

impl Status {
    /// The word the journal keeps.
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Done => "done",
            Status::Skipped => "skipped",
            Status::Failed => "failed",
            Status::Stopped => "stopped",
        }
    }
}

/// (`item`, `executable`, `pid`) → may that program be made to quit? (`ConfirmForceQuit`)
pub type ConfirmForceQuit<'a> = dyn Fn(&ReclaimItem, &str, i32) -> bool + Send + Sync + 'a;

/// (`argv`, `cwd`, `env`, `isCancelled`) → what the command said. (`commandRunner`)
pub type CommandRunner<'a> = dyn Fn(&[String], Option<&str>, &[(String, String)], &dyn Fn() -> bool) -> ShellResult
    + Send
    + Sync
    + 'a;

/// (`line`) → one line of what is being done (`log`, `note`).
pub type Line<'a> = dyn Fn(&str) + Send + Sync + 'a;

/// (`path`) → None once the helper moved the app to the Trash, or why it couldn't. (`elevate`)
pub type Elevate<'a> = dyn Fn(&str) -> Option<String> + Send + Sync + 'a;

/// (`project`, `env`) → the folder the tool would clear from now. (`commandResolver`)
pub type CommandResolver<'a> =
    dyn Fn(&str, &[(String, String)]) -> Option<String> + Send + Sync + 'a;

/// Whatever is handed over is cleaned unless a safety rule says no. How recently an item changed
/// is not one of them: that only decides what the recognizers tick by default.
///
/// Swift's labelled defaults with their defaults are `new` plus one chainable setter each.
pub struct Executor<'a> {
    store: Option<&'a Store>,
    log: Box<Line<'a>>,
    /// Told when a step waits for the person (Finder asking for a password). None sends it to `log`.
    note: Option<Box<Line<'a>>>,
    /// Asked before every step and while a command runs: true stops the run there.
    is_cancelled: Box<dyn Fn() -> bool + Send + Sync + 'a>,
    /// Moves an app that belongs to the system to the Trash without asking for a password, stopping
    /// first what it left running as root (the app's helper); returns None when it did, or why it
    /// couldn't. None: there is none.
    elevate: Option<Box<Elevate<'a>>>,
    confirm_force_quit: Option<Box<ConfirmForceQuit<'a>>>,
    /// Where the person's launchd agents are kept: theirs, and the ones for every user.
    agent_folders: Vec<String>,
    /// Environment for `.command` actions and for asking a tool where its cache is now. Empty
    /// inherits the app's own, which is what it identified with.
    command_env: Vec<(String, String)>,
    /// Asks a tool where it would clean from a project. Tests inject a fixture tool so a broken
    /// guard cannot reach the host's cache.
    command_resolver: Box<CommandResolver<'a>>,
    /// Whether a tool can be run now. A plan that deletes a cache because its tool was missing
    /// must not run once the tool is there. Tests inject the answer.
    tool_installed: Box<dyn Fn(&str) -> bool + Send + Sync + 'a>,
    /// Runs a `.command`. Tests inject a recorder and assert it is never called.
    command_runner: Box<CommandRunner<'a>>,
    /// Apps of the current item that only the helper can move: something of theirs runs as root.
    root_only: HashSet<String>,
    /// Things worth keeping in the journal about the current item, whatever its outcome.
    remarks: Vec<String>,
    /// Rows the current item's `.erase` actions removed.
    erased: usize,
    /// The current item was cut short by `is_cancelled`, after `finished` of its steps.
    stopped: bool,
    finished: u32,
}

/// A running program that holds something the item would remove.
struct InUse {
    program: Program,
    reason: String,
}

impl<'a> Executor<'a> {
    pub fn new(store: Option<&'a Store>, log: impl Fn(&str) + Send + Sync + 'a) -> Executor<'a> {
        Executor {
            store,
            log: Box::new(log),
            note: None,
            is_cancelled: Box::new(|| false),
            elevate: None,
            confirm_force_quit: None,
            agent_folders: vec![
                paths::append(&paths::home_dir(), "Library/LaunchAgents"),
                "/Library/LaunchAgents".into(),
            ],
            command_env: Vec::new(),
            command_resolver: Box::new(|project, env| {
                crate::recognizers::dev_cache::bun_cache_dir(
                    project,
                    &env.iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect::<Vec<_>>(),
                )
            }),
            tool_installed: Box::new(|tool| shell::which(tool).is_some()),
            command_runner: Box::new(|argv, cwd, env, cancel| {
                shell::run_full(
                    argv,
                    cwd,
                    3600.0,
                    &env.iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect::<Vec<_>>(),
                    cancel,
                )
            }),
            root_only: HashSet::new(),
            remarks: Vec::new(),
            erased: 0,
            stopped: false,
            finished: 0,
        }
    }

    /// Told when a step waits for the person (Finder asking for a password). None sends it to `log`.
    pub fn note(mut self, note: impl Fn(&str) + Send + Sync + 'a) -> Self {
        self.note = Some(Box::new(note));
        self
    }

    /// Asked before every step and while a command runs: true stops the run there.
    pub fn is_cancelled(mut self, is_cancelled: impl Fn() -> bool + Send + Sync + 'a) -> Self {
        self.is_cancelled = Box::new(is_cancelled);
        self
    }

    /// Moves an app that belongs to the system to the Trash without asking for a password, stopping
    /// first what it left running as root (the app's helper); None when it did, or why it couldn't.
    pub fn elevate(mut self, elevate: impl Fn(&str) -> Option<String> + Send + Sync + 'a) -> Self {
        self.elevate = Some(Box::new(elevate));
        self
    }

    pub fn confirm_force_quit(
        mut self,
        confirm: impl Fn(&ReclaimItem, &str, i32) -> bool + Send + Sync + 'a,
    ) -> Self {
        self.confirm_force_quit = Some(Box::new(confirm));
        self
    }

    /// Where the person's launchd agents are kept: theirs, and the ones for every user.
    pub fn agent_folders(mut self, agent_folders: Vec<String>) -> Self {
        self.agent_folders = agent_folders;
        self
    }

    /// Environment for `.command` actions and for asking a tool where its cache is now.
    pub fn command_env(mut self, command_env: Vec<(String, String)>) -> Self {
        self.command_env = command_env;
        self
    }

    /// Asks a tool where it would clean from a project.
    pub fn command_resolver(
        mut self,
        resolver: impl Fn(&str, &[(String, String)]) -> Option<String> + Send + Sync + 'a,
    ) -> Self {
        self.command_resolver = Box::new(resolver);
        self
    }

    /// Whether a tool can be run now.
    pub fn tool_installed(
        mut self,
        tool_installed: impl Fn(&str) -> bool + Send + Sync + 'a,
    ) -> Self {
        self.tool_installed = Box::new(tool_installed);
        self
    }

    /// Runs a `.command`.
    pub fn command_runner(
        mut self,
        runner: impl Fn(&[String], Option<&str>, &[(String, String)], &dyn Fn() -> bool) -> ShellResult
        + Send
        + Sync
        + 'a,
    ) -> Self {
        self.command_runner = Box::new(runner);
        self
    }

    fn log(&self, line: &str) {
        (self.log)(line);
    }

    /// Items whose turn hadn't come when the run was stopped have no outcome.
    pub fn run(&mut self, items: &[ReclaimItem]) -> Vec<Outcome> {
        let mut out = Vec::new();
        for item in items {
            if (self.is_cancelled)() {
                break;
            }
            out.push(self.run_one(item));
        }
        out
    }

    /// Paths an action would remove.
    pub fn paths(a: &ReclaimAction) -> Vec<String> {
        a.paths().into_iter().map(String::from).collect()
    }

    /// Commands an action would run.
    fn commands(a: &ReclaimAction) -> Vec<Vec<String>> {
        match a {
            ReclaimAction::Command { argv, .. } => vec![argv.clone()],
            ReclaimAction::Compound { actions } => {
                actions.iter().flat_map(Self::commands).collect()
            }
            _ => Vec::new(),
        }
    }

    /// bun's cache cleanup command. It only runs with a `target` that records the folder verified
    /// at planning time, because bun decides that folder from the environment.
    fn bun_cleanup(a: &ReclaimAction) -> bool {
        Self::commands(a).into_iter().any(|argv| {
            argv.first()
                .is_some_and(|first| paths::last_component(first) == "bun")
                && argv.iter().skip(1).take(3).eq(["pm", "cache", "rm"].iter())
        })
    }

    /// A running copy of the tool `argv` runs, if that tool waits for its other copies.
    pub fn busy(argv: &[String], programs: &[Program]) -> Option<Program> {
        if !argv
            .first()
            .is_some_and(|tool| LOCKING_TOOLS.contains(&paths::last_component(tool)))
        {
            return None;
        }
        programs
            .iter()
            .find(|p| LOCKING_TOOLS.contains(&p.name().as_str()))
            .cloned()
    }

    fn check(path: &str) -> Option<String> {
        if guards::is_denied(path) {
            return Some(l("受保护的位置", "protected location"));
        }
        let Ok(st) = std::fs::symlink_metadata(path) else {
            return Some(l("已经不存在", "no longer exists"));
        };
        if st.is_symlink() {
            return Some(l("是符号链接", "is a symlink"));
        }
        if st.st_flags() & sys::SF_RESTRICTED != 0 {
            return Some(l(
                "受 macOS 系统完整性保护",
                "protected by System Integrity Protection",
            ));
        }
        if guards::has_tracked_files(path) {
            return Some(l("里面有 git 跟踪的文件", "contains git-tracked files"));
        }
        None
    }

    /// A database whose records an item erases: it stays, so only where it is and who names it matter.
    fn check_database(path: &str) -> Option<String> {
        if guards::is_denied(path) {
            return Some(l("受保护的位置", "protected location"));
        }
        let Ok(st) = std::fs::symlink_metadata(path) else {
            return Some(l("已经不存在", "no longer exists"));
        };
        if !st.file_type().is_file() {
            return Some(l("不是普通文件", "is not a regular file"));
        }
        None
    }

    pub fn exists(p: &str) -> bool {
        std::fs::symlink_metadata(p).is_ok()
    }

    /// An app's caches and data folders come and go while it runs (window state, logs), so the
    /// ones gone since the scan are dropped instead of failing the whole item. `keep` (the app
    /// itself) stays, so a missing app is still reported.
    pub fn existing(a: &ReclaimAction, keep: Option<&str>) -> ReclaimAction {
        match a {
            ReclaimAction::DeleteAll { paths } => ReclaimAction::DeleteAll {
                paths: paths
                    .iter()
                    .filter(|p| Some(p.as_str()) == keep || Self::exists(p))
                    .cloned()
                    .collect(),
            },
            ReclaimAction::Compound { actions } => ReclaimAction::Compound {
                actions: actions
                    .iter()
                    .filter_map(|x| match x {
                        ReclaimAction::Trash { path } | ReclaimAction::Delete { path } => {
                            (Some(path.as_str()) == keep || Self::exists(path)).then(|| x.clone())
                        }
                        _ => Some(Self::existing(x, keep)),
                    })
                    .collect(),
            },
            _ => a.clone(),
        }
    }

    fn run_one(&mut self, item: &ReclaimItem) -> Outcome {
        let mut asked: HashSet<i32> = HashSet::new();
        while !(self.is_cancelled)() {
            let error = match self.checked_run(item) {
                Ok(outcome) => return outcome,
                Err(error) => error,
            };
            // With nobody to ask, or asked about this program already: the item is skipped.
            let fresh = self.confirm_force_quit.is_some() && asked.insert(error.program.pid);
            let Some(target) = fresh
                .then(|| BlockingProcess::new(&error.program))
                .flatten()
            else {
                return self.finish(item, Status::Skipped, 0, &error.reason, 0, 0, "");
            };
            if (self.is_cancelled)() {
                break;
            }
            let approved = self
                .confirm_force_quit
                .as_ref()
                .is_some_and(|confirm| confirm(item, &target.executable, error.program.pid));
            if (self.is_cancelled)() {
                break;
            }
            if !approved {
                return self.finish(item, Status::Skipped, 0, &error.reason, 0, 0, "");
            }
            // A program can release a file, exit or be replaced while the dialog is open.
            let Some(current) = guards::running_programs() else {
                return self.finish(item, Status::Skipped, 0, &error.reason, 0, 0, "");
            };
            if current.iter().any(|g| {
                g.pid == error.program.pid
                    && g.uid == error.program.uid
                    && g.command == error.program.command
            }) {
                if (self.is_cancelled)() {
                    break;
                }
                if !target.force_quit(&self.is_cancelled) {
                    if (self.is_cancelled)() {
                        break;
                    }
                    let why = l(
                        &format!("无法退出 PID {}", error.program.pid),
                        &format!("Could not quit PID {}", error.program.pid),
                    );
                    return self.finish(item, Status::Skipped, 0, &why, 0, 0, "");
                }
            }
            // Rebuild the plan for this item and repeat every guard before acting.
        }
        let stopped = l("已停止", "Stopped");
        self.finish(item, Status::Stopped, 0, &stopped, 0, 0, "")
    }

    fn checked_run(&mut self, original: &ReclaimItem) -> Result<Outcome, InUse> {
        let mut item = original.clone();
        if item.app.is_some() {
            item.action = Self::existing(&item.action, item.path.as_deref());
        }
        let paths = Self::paths(&item.action);
        let argvs = Self::commands(&item.action);
        let dbs = item.action.databases();
        let acts = !paths.is_empty() || !argvs.is_empty() || !dbs.is_empty();
        // The list is older than the disk: an app removed meanwhile is reported, not half cleaned.
        if let Some(app) = &item.app
            && (!Self::exists(app) || !acts)
        {
            let gone = l(
                &format!("{} 已经不在了", fmt::tilde(app)),
                &format!("{} is no longer there", fmt::tilde(app)),
            );
            return Ok(self.finish(&item, Status::Skipped, 0, &gone, 0, 0, ""));
        }
        for p in &paths {
            if let Some(why) = Self::check(p) {
                return Ok(self.finish(
                    &item,
                    Status::Skipped,
                    0,
                    &format!("{}: {why}", fmt::tilde(p)),
                    0,
                    0,
                    "",
                ));
            }
        }
        for db in &dbs {
            if let Some(why) = Self::check_database(db) {
                return Ok(self.finish(
                    &item,
                    Status::Skipped,
                    0,
                    &format!("{}: {why}", fmt::tilde(db)),
                    0,
                    0,
                    "",
                ));
            }
        }
        // Plans saved before `target` existed still carry bun's cleanup command with no
        // record of the folder it verified: run a fresh scan instead of guessing.
        if item.target.is_none() && (item.id == "cache:bun" || Self::bun_cleanup(&item.action)) {
            let old = l(
                "这份列表是旧版本生成的，没法再确认 bun 会清哪个目录，重新扫描后再清理",
                "this list predates the check for where bun clears; scan again before cleaning",
            );
            return Ok(self.finish(&item, Status::Skipped, 0, &old, 0, 0, ""));
        }
        let mut programs = match if acts {
            guards::running_programs()
        } else {
            Some(Vec::new())
        } {
            Some(programs) => programs,
            None => {
                let unknown = l(
                    "没法确认有没有程序在用",
                    "Can't tell whether a program is using it",
                );
                return Ok(self.finish(&item, Status::Skipped, 0, &unknown, 0, 0, ""));
            }
        };
        // The app whose background programs this item stops before it goes.
        let mut stopping: Option<String> = None;
        self.root_only.clear();
        if let Some(app) = &item.app {
            let name = privileged::deleting_path_extension(crate::paths::last_component(app));
            let mine = guards::programs_in_app(app, &programs);
            if let Some(p) = guards::main_program_of_app(app, &mine) {
                let summary = p.summary();
                let pid = p.pid;
                return Err(InUse {
                    program: p,
                    reason: l(
                        &format!("{name} 正在运行（{summary}，PID {pid}）"),
                        &format!("{name} is running ({summary}, PID {pid}); quit it first"),
                    ),
                });
            }
            // The app is closed, but something of it still runs: a daemon, an agent, a helper.
            // Nobody can quit those by hand, so uninstalling stops them. Its caches alone don't.
            if let Some(p) = mine.first() {
                if !paths.iter().any(|x| x == app) {
                    let summary = p.summary();
                    return Err(InUse {
                        program: p.clone(),
                        reason: l(
                            &format!(
                                "{name} 的后台程序还在运行（{summary}，PID {}），它在用的缓存不动",
                                p.pid
                            ),
                            &format!(
                                "A background program of {name} is still running ({summary}, PID {})",
                                p.pid
                            ),
                        ),
                    });
                }
                // Somebody else's (root's daemon) takes the helper to stop.
                if let Some(r) = mine.iter().find(|g| g.uid != getuid()) {
                    if self.elevate.is_none() {
                        let off = l(
                            &format!(
                                "{name} 有后台服务以管理员权限在运行（{}，PID {}），要先停掉它才能卸载：在 Broom 的设置里打开「卸载系统应用时不用输密码」，再试一次",
                                r.summary(),
                                r.pid
                            ),
                            &format!(
                                "{name} has a background service running with administrator rights ({}, PID {}) that must be stopped first: turn on “Uninstall system apps without a password” in Broom's Settings and try again",
                                r.summary(),
                                r.pid
                            ),
                        );
                        return Ok(self.finish(&item, Status::Skipped, 0, &off, 0, 0, ""));
                    }
                    self.root_only.insert(app.clone());
                }
                stopping = Some(app.clone());
                let pids: HashSet<i32> = mine.iter().map(|g| g.pid).collect();
                programs.retain(|g| !pids.contains(&g.pid));
            }
        }
        for path in paths.iter().map(String::as_str).chain(dbs.iter().copied()) {
            if let Some(p) = guards::program_using(path, &programs) {
                let summary = p.summary();
                let reason = l(
                    &format!("{summary}（PID {}）正在用", p.pid),
                    &format!("in use by {summary} (PID {})", p.pid),
                );
                return Err(InUse {
                    program: p,
                    reason: format!("{}: {reason}", fmt::tilde(path)),
                });
            }
        }
        for argv in &argvs {
            if let Some(p) = Self::busy(argv, &programs) {
                let summary = p.summary();
                let pid = p.pid;
                return Err(InUse {
                    program: p,
                    reason: l(
                        &format!(
                            "{summary}（PID {pid}）还在运行，{} 要等它退出才能清缓存",
                            argv[0]
                        ),
                        &format!(
                            "{summary} (PID {pid}) is still running; {} can't clean its cache until it exits",
                            argv[0]
                        ),
                    ),
                });
            }
        }
        // A command that clears a folder the tool locates: ask the tool again now, and run the
        // same guards on the folder it names, not only on the one the plan was built from.
        if let Some(target) = &item.target {
            let mismatch = {
                let current = |project: &str| (self.command_resolver)(project, &self.command_env);
                target.mismatch(&current, &self.tool_installed)
            };
            if let Some(why) = mismatch {
                return Ok(self.finish(&item, Status::Skipped, 0, &why, 0, 0, ""));
            }
            if let Some(why) = Self::check(target.path()) {
                return Ok(self.finish(
                    &item,
                    Status::Skipped,
                    0,
                    &format!("{}: {why}", fmt::tilde(target.path())),
                    0,
                    0,
                    "",
                ));
            }
            // The verified folder may be reached through a path with an alias in it: run the
            // guards on the canonical directory too, and look for a program using it there.
            let real = CommandTarget::canonical(target.path());
            if real != target.path()
                && let Some(why) = Self::check(&real)
            {
                return Ok(self.finish(
                    &item,
                    Status::Skipped,
                    0,
                    &format!("{}: {why}", fmt::tilde(&real)),
                    0,
                    0,
                    "",
                ));
            }
            let user = guards::program_using(target.path(), &programs).or_else(|| {
                (real != target.path())
                    .then(|| guards::program_using(&real, &programs))
                    .flatten()
            });
            if let Some(p) = user {
                let summary = p.summary();
                let pid = p.pid;
                return Err(InUse {
                    program: p,
                    reason: l(
                        &format!(
                            "{}: {summary}（PID {pid}）正在用",
                            fmt::tilde(target.path())
                        ),
                        &format!(
                            "{}: in use by {summary} (PID {pid})",
                            fmt::tilde(target.path())
                        ),
                    ),
                });
            }
        }
        if let Some(app) = &stopping {
            let name = privileged::deleting_path_extension(crate::paths::last_component(app));
            let line = l(
                &format!("正在停掉 {name} 的后台程序"),
                &format!("Stopping {name}'s background programs"),
            );
            self.say(&line);
            let jobs = privileged::app_services::jobs(app, &[], &self.agent_folders);
            let left = privileged::app_services::stop(app, &jobs, getuid(), 3.0);
            // What is left is root's, and the helper's to stop; anything else wouldn't go.
            if left.is_none()
                || (left.as_ref().is_some_and(|left| !left.is_empty())
                    && !self.root_only.contains(app))
            {
                let pid = left.as_ref().and_then(|left| left.first()).copied();
                let why = l(
                    &format!(
                        "{name} 的后台程序停不掉{}",
                        pid.map(|pid| format!("（PID {pid}）")).unwrap_or_default()
                    ),
                    &format!(
                        "couldn't stop {name}'s background programs{}",
                        pid.map(|pid| format!(" (PID {pid})")).unwrap_or_default()
                    ),
                );
                return Ok(self.finish(&item, Status::Skipped, 0, &why, 0, 0, ""));
            }
        }
        let mut detail: Vec<String> = Vec::new();
        // Record what a venv contained before it goes, so it can be rebuilt faithfully.
        for p in Self::paths(&item.action) {
            if paths::exists(&format!("{p}/pyvenv.cfg")) {
                detail.push(self.venv_snapshot(&p));
            }
        }
        // Measure the disk the item is on: it may be an external one.
        let disk = Self::paths(&item.action)
            .iter()
            .find_map(|p| volume::mount_point_of(p))
            .unwrap_or_else(|| crate::firmlinks::DATA_ROOT.to_string());
        let before = volume::VolumeInfo::free_bytes(&disk);
        self.erased = 0;
        self.stopped = false;
        self.finished = 0;
        self.remarks.clear();
        let mut error = self.perform(&item.action);
        let after = volume::VolumeInfo::free_bytes(&disk);
        // Say so when part of the item already went: an app in the Trash with its data still in place.
        if self.stopped && self.finished > 0 {
            let steps = self.finished;
            error = Some(l(
                &format!("已停止，这一项只做了一部分（{steps} 步）"),
                &format!("stopped; only part of this item was done ({steps} steps)"),
            ));
        }
        if self.erased > 0 {
            let erased = self.erased;
            detail.push(l(
                &format!("清除了 {erased} 条记录"),
                &format!("erased {erased} records"),
            ));
        }
        if let Some(error) = &error {
            detail.push(error.clone());
        }
        detail.extend(self.remarks.iter().cloned());
        let status = match error {
            None => Status::Done,
            Some(_) if self.stopped => Status::Stopped,
            Some(_) => Status::Failed,
        };
        let freed = after as i64 - before as i64;
        let message = error.unwrap_or_default();
        Ok(self.finish(
            &item,
            status,
            freed,
            &message,
            before,
            after,
            &detail.join("\n"),
        ))
    }

    /// A line for the person: a note when there is somebody watching one, else two spaces of log.
    fn say(&self, line: &str) {
        match &self.note {
            Some(note) => note(line),
            None => self.log(&format!("  {line}")),
        }
    }

    fn halt(&mut self) -> String {
        self.stopped = true;
        l("已停止", "stopped")
    }

    /// One action, unless the run was stopped; counts the steps that went through.
    fn perform(&mut self, a: &ReclaimAction) -> Option<String> {
        if (self.is_cancelled)() {
            return Some(self.halt());
        }
        let error = self.step(a);
        if matches!(
            a,
            ReclaimAction::Delete { .. }
                | ReclaimAction::Trash { .. }
                | ReclaimAction::Command { .. }
                | ReclaimAction::Erase { .. }
        ) && error.is_none()
        {
            self.finished += 1;
        }
        error
    }

    fn step(&mut self, a: &ReclaimAction) -> Option<String> {
        match a {
            ReclaimAction::Delete { path: p } => {
                self.log(&format!("  rm  {}", fmt::tilde(p)));
                if remove_recursive(p) == 0 {
                    return None;
                }
                Some(format!("removefile: {}", privileged::strerror()))
            }
            ReclaimAction::DeleteAll { paths: ps } => {
                for p in ps.iter().filter(|p| paths::exists(p)) {
                    if let Some(e) = self.perform(&ReclaimAction::Delete { path: p.clone() }) {
                        return Some(e);
                    }
                }
                None
            }
            ReclaimAction::Trash { path: p } => self.trash(p),
            ReclaimAction::Command { argv, cwd } => {
                self.log(&format!("  $ {}", argv.join(" ")));
                // If a uv starts after the check above, give up on its lock in 30 s rather than 5 minutes.
                let mut env = self.command_env.clone();
                if argv
                    .first()
                    .is_some_and(|first| LOCKING_TOOLS.contains(&paths::last_component(first)))
                {
                    set(&mut env, "UV_LOCK_TIMEOUT", "30");
                }
                let r = (self.command_runner)(argv, cwd.as_deref(), &env, &self.is_cancelled);
                if !r.ok() && (self.is_cancelled)() {
                    return Some(self.halt());
                }
                if r.ok() {
                    return None;
                }
                // The end of what it said: the error is always last.
                let tail: String = r
                    .stderr
                    .chars()
                    .rev()
                    .take(400)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                Some(format!("exit {}: {}", r.status, tail.trim()))
            }
            ReclaimAction::Erase { db, sql } => {
                self.log(&format!("  erase  {}", fmt::tilde(db)));
                match foreign_db::erase(db, sql) {
                    Ok(rows) => {
                        self.erased += rows;
                        None
                    }
                    Err(e) => Some(e.to_string()),
                }
            }
            ReclaimAction::Compound { actions: acts } => {
                for x in acts {
                    if let Some(e) = self.perform(x) {
                        return Some(e);
                    }
                }
                None
            }
            ReclaimAction::None => Some(l("这一项只提供指引", "guide-only item")),
        }
    }

    fn trash(&mut self, p: &str) -> Option<String> {
        self.log(&format!("  trash  {}", fmt::tilde(p)));
        // Something of it runs as root: only the helper can stop that, so only it moves the app.
        // Moved by anyone else, the service would keep running from the Trash.
        let failure = self
            .root_only
            .contains(p)
            .then_some(self.elevate.as_ref())
            .flatten()
            .map(|elevate| {
                self.log(&format!("  helper  {}", fmt::tilde(p)));
                elevate(p).or_else(|| Self::exists(p).then(|| "still there".to_string()))
            });
        if let Some(why) = failure.flatten() {
            if (self.is_cancelled)() {
                return Some(self.halt());
            }
            return Some(l(
                &format!("卸载助手没能卸载它：{why}"),
                &format!("the helper couldn't uninstall it: {why}"),
            ));
        }
        let description = match trash_item(p) {
            Ok(()) => return None,
            Err(description) => description,
        };
        // An app installed by the App Store or an installer belongs to root: Finder moves it,
        // asking for an administrator's password as when you drag it to the Trash.
        if !p.ends_with(".app") {
            return Some(description);
        }
        // The helper moves it without a password. If it can't, Finder is still asked.
        if self.elevate.is_some() {
            self.log(&format!("  helper  {}", fmt::tilde(p)));
            let failure = self.elevate.as_ref().and_then(|elevate| elevate(p));
            if let Some(why) = failure {
                // A failed connection already names the helper.
                let line = if why.starts_with("helper:") {
                    why
                } else {
                    format!("helper: {why}")
                };
                self.log(&format!("  {line}"));
                self.remarks.push(line);
            } else if !Self::exists(p) {
                return None;
            }
            if (self.is_cancelled)() {
                return Some(self.halt());
            }
        }
        self.log(&format!("  finder  {}", fmt::tilde(p)));
        let waiting = l(
            "正在请访达把它移到废纸篓：访达可能会要管理员密码，或者先问要不要允许控制访达",
            "Asking Finder to move it to the Trash: Finder may ask for an administrator password, or first for permission to control Finder",
        );
        self.say(&waiting);
        // Two minutes to answer Finder: after that nobody is at the dialog.
        let r = shell::run_full(
            &[
                "osascript".into(),
                "-e".into(),
                "on run argv".into(),
                "-e".into(),
                "tell application \"Finder\" to delete (POSIX file (item 1 of argv) as alias)"
                    .into(),
                "-e".into(),
                "end run".into(),
                p.to_string(),
            ],
            None,
            120.0,
            &[],
            &self.is_cancelled,
        );
        if r.ok() && !Self::exists(p) {
            return None;
        }
        if (self.is_cancelled)() {
            return Some(self.halt());
        }
        Some(l(
            &format!("{description}；交给访达也没成功，可以在访达里把它拖到废纸篓"),
            &format!(
                "{description}; Finder couldn't move it either. Drag it to the Trash in Finder"
            ),
        ))
    }

    fn venv_snapshot(&self, venv: &str) -> String {
        let mut out = format!("venv {venv}\n");
        if let Ok(cfg) = std::fs::read_to_string(format!("{venv}/pyvenv.cfg")) {
            out += &cfg;
        }
        let py = format!("{venv}/bin/python");
        let mut r = shell::run(&[
            "uv".into(),
            "pip".into(),
            "freeze".into(),
            "--python".into(),
            py.clone(),
        ]);
        if !r.ok() {
            r = shell::run(&[py, "-m".into(), "pip".into(), "freeze".into()]);
        }
        if r.ok() {
            out += &format!("--- freeze\n{}", r.stdout);
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn finish(
        &mut self,
        item: &ReclaimItem,
        status: Status,
        freed: i64,
        msg: &str,
        before: u64,
        after: u64,
        detail: &str,
    ) -> Outcome {
        let (action_name, command): (&str, Option<String>) = match &item.action {
            ReclaimAction::Delete { .. } | ReclaimAction::DeleteAll { .. } => ("delete", None),
            ReclaimAction::Trash { .. } => ("trash", None),
            ReclaimAction::Erase { .. } => ("erase", None),
            ReclaimAction::Command { argv, .. } => ("command", Some(argv.join(" "))),
            ReclaimAction::Compound { actions: acts } => (
                if item.app.is_some() && item.action.is_trash_only() {
                    "uninstall"
                } else {
                    "compound"
                },
                Self::commands(&ReclaimAction::Compound {
                    actions: acts.clone(),
                })
                .first()
                .map(|argv| argv.join(" ")),
            ),
            ReclaimAction::None => ("none", None),
        };
        if let Some(store) = self.store {
            let _ = store.run(
                "INSERT INTO journal(ts, action, item_id, path, command, estimated, free_before, free_after, restore, status, detail)
                    VALUES(?,?,?,?,?,?,?,?,?,?,?)",
                &[
                    Value::Real(fmt::now()),
                    Value::Text(Some(action_name.to_string())),
                    Value::Text(Some(item.id.clone())),
                    Value::Text(item.path.clone()),
                    Value::Text(command),
                    Value::Int(item.estimate as i64),
                    Value::Int(before as i64),
                    Value::Int(after as i64),
                    Value::Text(item.restore.clone()),
                    Value::Text(Some(status.as_str().to_string())),
                    Value::Text(Some(if detail.is_empty() { msg } else { detail }.to_string())),
                ],
            );
        }
        Outcome {
            item: item.clone(),
            status,
            freed,
            message: msg.to_string(),
        }
    }
}

/// Tools whose cache commands wait for every running copy to exit: `uv cache prune` sits on the
/// cache lock for up to 5 minutes, then fails.
pub static LOCKING_TOOLS: [&str; 2] = ["uv", "uvx"];

/// Sets `key` to `value` in an environment kept as a list, as a dictionary would.
fn set(env: &mut Vec<(String, String)>, key: &str, value: &str) {
    env.retain(|(k, _)| k != key);
    env.push((key.to_string(), value.to_string()));
}

unsafe extern "C" {
    /// BSD `removefile(3)`.
    fn removefile(
        path: *const std::ffi::c_char,
        state: *mut std::ffi::c_void,
        flags: u32,
    ) -> std::ffi::c_int;
}

/// `REMOVEFILE_RECURSIVE` of `<removefile.h>`: "if path is a directory, recurse".
const REMOVEFILE_RECURSIVE: u32 = 1;

/// Deletes a file, or a folder with everything in it, the way `rm -r` does (no Trash).
fn remove_recursive(path: &str) -> std::ffi::c_int {
    let Some(p) = sys::cs(path) else {
        return libc::EINVAL;
    };
    // SAFETY: plain syscall on a valid C string.
    unsafe { removefile(p.as_ptr(), std::ptr::null_mut(), REMOVEFILE_RECURSIVE) }
}

/// Moves `p` to the Trash as the Finder does; Err: what went wrong, as the system words it.
fn trash_item(p: &str) -> Result<(), String> {
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(p));
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&url, None)
            .map_err(|e| e.localizedDescription().to_string())
    })
}

fn getuid() -> u32 {
    // SAFETY: plain syscall.
    unsafe { libc::getuid() }
}

/// The audit token binds a confirmation to one process even if macOS reuses its PID.
pub struct BlockingProcess {
    token: AuditToken,
    pub executable: String,
}

/// `audit_token_t`: the eight words the kernel stamps a process with.
#[repr(C)]
#[derive(Clone, Copy)]
struct AuditToken([u32; 8]);

const MAXPATHLEN: usize = 1024;

unsafe extern "C-unwind" {
    fn task_name_for_pid(
        target_tport: libc::mach_port_t,
        pid: libc::c_int,
        task_name: *mut libc::mach_port_t,
    ) -> libc::kern_return_t;
    fn mach_port_deallocate(
        target_tport: libc::mach_port_t,
        name: libc::mach_port_t,
    ) -> libc::kern_return_t;
    fn proc_pidpath_audittoken(
        audittoken: *const AuditToken,
        buffer: *mut libc::c_void,
        buffersize: u32,
    ) -> libc::c_int;
    fn proc_signal_with_audittoken(audittoken: *const AuditToken, sig: libc::c_int) -> libc::c_int;
}

/// `TASK_AUDIT_TOKEN` of `<mach/task_info.h>`.
const TASK_AUDIT_TOKEN: libc::task_flavor_t = 15;

impl BlockingProcess {
    /// None for a program of Apple's own, one of the system's, or somebody else's: only a program
    /// of the person's, outside the system folders, may be quit with their consent.
    pub fn new(program: &Program) -> Option<BlockingProcess> {
        let pid = program.pid;
        if !(pid > 1
            && pid != getpid()
            && pid != getppid()
            && getuid() != 0
            && program.uid == getuid())
        {
            return None;
        }
        let mut port: libc::mach_port_t = 0;
        // SAFETY: plain syscall, with a valid out-pointer.
        if unsafe { task_name_for_pid(sys::mach_task_self(), pid, &mut port) } != libc::KERN_SUCCESS
        {
            return None;
        }
        let found = audit_token(port);
        // SAFETY: the port was obtained above and is no longer needed.
        unsafe { mach_port_deallocate(sys::mach_task_self(), port) };
        let (token, executable) = found?;
        Some(BlockingProcess { token, executable })
    }

    /// Kills the process the token names, whoever has its PID now. True when it has gone: ESRCH
    /// also means the program quit while its confirmation was open.
    pub fn force_quit(&self, is_cancelled: &dyn Fn() -> bool) -> bool {
        // SAFETY: the token is the kernel's own.
        let error = unsafe { proc_signal_with_audittoken(&self.token, libc::SIGKILL) };
        if error == libc::ESRCH {
            return true;
        }
        if error != 0 {
            return false;
        }
        // Delivery is asynchronous. Give the original process time to exit before rechecking the item.
        let mut path = [0u8; 4 * MAXPATHLEN];
        let deadline = Instant::now() + Duration::from_secs(2);
        // SAFETY: the buffer's size is passed along with it.
        while unsafe {
            proc_pidpath_audittoken(&self.token, path.as_mut_ptr().cast(), path.len() as u32)
        } > 0
        {
            if Instant::now() >= deadline || is_cancelled() {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }
}

fn getpid() -> i32 {
    // SAFETY: plain syscall.
    unsafe { libc::getpid() }
}

fn getppid() -> i32 {
    // SAFETY: plain syscall.
    unsafe { libc::getppid() }
}

/// The audit token of the task `port` names, and its program when it is not the system's own.
fn audit_token(port: libc::mach_port_t) -> Option<(AuditToken, String)> {
    let mut value = AuditToken([0; 8]);
    let capacity = std::mem::size_of::<AuditToken>() / std::mem::size_of::<libc::integer_t>();
    let mut count = capacity as libc::mach_msg_type_number_t;
    // SAFETY: `value` holds exactly the `capacity` integers the flavor returns.
    let result = unsafe {
        libc::task_info(
            port,
            TASK_AUDIT_TOKEN,
            value.0.as_mut_ptr() as libc::task_info_t,
            &mut count,
        )
    };
    if result != libc::KERN_SUCCESS || count as usize != capacity {
        return None;
    }
    let mut path = [0u8; 4 * MAXPATHLEN];
    // SAFETY: the buffer's size is passed along with it.
    let length =
        unsafe { proc_pidpath_audittoken(&value, path.as_mut_ptr().cast(), path.len() as u32) };
    if length <= 0 {
        return None;
    }
    let executable = String::from_utf8_lossy(&path[..length as usize]).into_owned();
    if ["/System/Library/", "/usr/libexec/", "/sbin/", "/usr/sbin/"]
        .iter()
        .any(|folder| executable.starts_with(folder))
    {
        return None;
    }
    Some((value, executable))
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::model::{Planner, Thing, ThingKind, Tier};

    type Flag = Arc<AtomicBool>;

    fn flag() -> Flag {
        Arc::new(AtomicBool::new(false))
    }

    /// A scratch folder on the data volume (APFS, so clones work).
    struct Fixture {
        base: std::path::PathBuf,
        root: String,
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            static N: AtomicU64 = AtomicU64::new(0);
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let base = std::env::temp_dir().join(format!(
                "smd-tests/{nanos:x}-{}",
                N.fetch_add(1, Ordering::Relaxed)
            ));
            let root = format!("{}/{}", base.display(), name);
            std::fs::create_dir_all(&root).expect("mkdir");
            Fixture { base, root }
        }

        fn path(&self, rel: &str) -> String {
            format!("{}/{}", self.root, rel)
        }

        /// A file of `mb` megabytes: zeros, with something in every block so the file system
        /// doesn't make holes of them.
        fn file(&self, rel: &str, mb: usize) -> String {
            let mut bytes = vec![0u8; mb.max(1) << 20];
            for b in bytes.chunks_mut(4096) {
                b[0] = 1;
            }
            self.bytes(rel, &bytes)
        }

        fn text(&self, rel: &str, text: &str) -> String {
            self.bytes(rel, text.as_bytes())
        }

        fn bytes(&self, rel: &str, bytes: &[u8]) -> String {
            let p = self.path(rel);
            std::fs::create_dir_all(paths::deleting_last(&p)).expect("mkdir");
            std::fs::File::create(&p)
                .expect("create")
                .write_all(bytes)
                .expect("write");
            p
        }

        /// Starts a program whose command line names `rel`, like an MCP server npx runs. Stop it
        /// with `Running::terminate`.
        fn running_program_using(&self, rel: &str) -> Running {
            self.text(rel, "");
            let child = Command::new("/usr/bin/tail")
                .arg("-f")
                .arg(self.path(rel))
                .stdout(Stdio::null())
                .spawn()
                .expect("tail");
            Running(Some(child))
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    /// A program started by a test, stopped when it is dropped.
    struct Running(Option<Child>);

    impl Running {
        fn pid(&self) -> i32 {
            self.0.as_ref().expect("still held").id() as i32
        }

        fn is_running(&mut self) -> bool {
            self.0
                .as_mut()
                .is_some_and(|child| child.try_wait().expect("wait").is_none())
        }

        fn terminate(&mut self) {
            if let Some(mut child) = self.0.take() {
                // SAFETY: signalling a child of this process.
                unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
                let _ = child.wait();
            }
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.terminate();
        }
    }

    fn item(
        id: &str,
        path: Option<String>,
        tier: Tier,
        action: ReclaimAction,
        preselected: bool,
    ) -> ReclaimItem {
        ReclaimItem::new(id, "x", path, 1, None, tier, action, None, "", preselected)
    }

    fn delete(path: &str) -> ReclaimAction {
        ReclaimAction::Delete {
            path: path.to_string(),
        }
    }

    #[test]
    fn denied_locations() {
        let h = paths::home_dir();
        assert!(guards::is_denied(&format!(
            "{h}/Library/Mobile Documents/com~apple~CloudDocs/a"
        )));
        assert!(guards::is_denied(&format!(
            "{h}/Pictures/Photos Library.photoslibrary"
        )));
        assert!(guards::is_denied(&format!("{h}/workspace/x/.git")));
        assert!(guards::is_denied(&h));
        assert!(guards::is_denied("/Volumes"));
        assert!(guards::is_denied(crate::firmlinks::DATA_ROOT)); // a disk's root folder
        assert!(!guards::is_denied(&format!("{h}/workspace/x/node_modules")));
    }

    #[test]
    fn covered_items_are_not_counted_twice() {
        let mut a = item("a", None, Tier::Regenerable, ReclaimAction::None, true);
        let mut b = item("b", None, Tier::Regenerable, ReclaimAction::None, true);
        a.bytes = 10;
        a.estimate = 10;
        b.bytes = 5;
        b.estimate = 5;
        a.covers = vec!["b".into()];
        let mut t = Thing::new("t", ThingKind::DevCache, "t", None, 10);
        t.items = vec![a, b];
        assert_eq!(t.reclaimable(), 10);
        assert_eq!(Planner::plan(std::slice::from_ref(&t), None).freed, 10);
    }

    #[test]
    fn executor_refuses_protected_and_tracked_paths() {
        let f = Fixture::new("tracked");
        std::fs::create_dir_all(f.path("repo")).expect("mkdir");
        assert!(shell::run(&["git".into(), "init".into(), "-q".into(), f.path("repo")]).ok());
        f.file("repo/out/final.mp4", 1);
        assert!(
            shell::run(&[
                "git".into(),
                "-C".into(),
                f.path("repo"),
                "add".into(),
                "out/final.mp4".into()
            ])
            .ok()
        );
        let tracked = item(
            "x",
            Some(f.path("repo/out")),
            Tier::Regenerable,
            delete(&f.path("repo/out")),
            true,
        );
        let o = Executor::new(None, |_: &str| {})
            .run(std::slice::from_ref(&tracked))
            .remove(0);
        assert_eq!(o.status, Status::Skipped);
        assert!(paths::exists(&f.path("repo/out/final.mp4")));

        // A broken repo must also block deletion.
        f.text("broken/.git/HEAD", "garbage");
        f.file("broken/out/x.bin", 1);
        let broken = item(
            "y",
            Some(f.path("broken/out")),
            Tier::Regenerable,
            delete(&f.path("broken/out")),
            true,
        );
        let o = Executor::new(None, |_: &str| {})
            .run(std::slice::from_ref(&broken))
            .remove(0);
        assert_eq!(o.status, Status::Skipped);

        // Untracked, old, regenerable: deleted, and the space is measured.
        f.file("plain/node_modules/x.bin", 2);
        let plain = item(
            "z",
            Some(f.path("plain/node_modules")),
            Tier::Regenerable,
            delete(&f.path("plain/node_modules")),
            true,
        );
        let o = Executor::new(None, |_: &str| {})
            .run(std::slice::from_ref(&plain))
            .remove(0);
        assert_eq!(o.status, Status::Done);
        assert!(!paths::exists(&f.path("plain/node_modules")));
    }

    #[test]
    fn running_programs_keep_their_files() {
        let f = Fixture::new("inuse");
        f.file("npx/ccc/node_modules/x.bin", 1);
        let server = f.running_program_using("npx/ccc/node_modules/server.js");
        let npx = item(
            "n",
            Some(f.path("npx/ccc")),
            Tier::Regenerable,
            delete(&f.path("npx/ccc")),
            true,
        );
        let o = Executor::new(None, |_: &str| {})
            .run(std::slice::from_ref(&npx))
            .remove(0);
        assert_eq!(o.status, Status::Skipped);
        assert!(
            o.message.contains("tail") && o.message.contains(&format!("PID {}", server.pid())),
            "{}",
            o.message
        ); // says who
        assert!(paths::exists(&f.path("npx/ccc/node_modules/x.bin")));
        // A folder whose name only starts the same is not in use.
        let running = guards::running_programs().expect("ps");
        assert!(guards::program_using(&f.path("npx/cc"), &running).is_none());
        drop(server);
    }

    #[test]
    fn force_quit_requires_consent_and_checks_for_other_users_of_the_item() {
        let f = Fixture::new("forcequit");
        let mut first = f.running_program_using("occupied/one");
        let mut second = f.running_program_using("occupied/two");
        let dir = f.path("occupied");
        let busy = item(
            "busy",
            Some(dir.clone()),
            Tier::Regenerable,
            delete(&dir),
            false,
        );
        let pids = [first.pid(), second.pid()];
        let confirmed = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
        let mut executor = Executor::new(None, |_: &str| {}).confirm_force_quit({
            let busy = busy.clone();
            let seen = Arc::clone(&seen);
            let confirmed = Arc::clone(&confirmed);
            move |blocked, executable, pid| {
                seen.lock().expect("lock").push(
                    blocked.id == busy.id && executable.ends_with("/tail") && pids.contains(&pid),
                );
                let mut confirmed = confirmed.lock().expect("lock");
                confirmed.push(pid);
                confirmed.len() == 1
            }
        });
        let partial = executor.run(std::slice::from_ref(&busy));
        assert_eq!(
            partial.first().map(|o| o.status),
            Some(Status::Skipped),
            "{}",
            partial[0].message
        );
        assert_eq!(
            confirmed
                .lock()
                .expect("lock")
                .clone()
                .into_iter()
                .collect::<HashSet<_>>(),
            pids.into_iter().collect()
        );
        assert!(paths::exists(&dir));
        let remaining = [first.is_running(), second.is_running()];
        assert_eq!(remaining.iter().filter(|r| **r).count(), 1);
        let left = if remaining[0] { pids[0] } else { pids[1] };
        let final_ = Executor::new(None, |_: &str| {})
            .confirm_force_quit(move |_, _, pid| pid == left)
            .run(std::slice::from_ref(&busy));
        assert_eq!(
            final_.first().map(|o| o.status),
            Some(Status::Done),
            "{}",
            final_[0].message
        );
        assert!(!paths::exists(&dir));
        assert!(seen.lock().expect("lock").iter().all(|saw| *saw));
    }

    #[test]
    fn cancellation_during_force_quit_confirmation_leaves_the_program_running() {
        let f = Fixture::new("cancelquit");
        let mut server = f.running_program_using("cache/sample");
        let dir = f.path("cache");
        let cache = item(
            "cache",
            Some(dir.clone()),
            Tier::Regenerable,
            delete(&dir),
            false,
        );
        let cancel = flag();
        let result = Executor::new(None, |_: &str| {})
            .is_cancelled({
                let cancel = cancel.clone();
                move || cancel.load(Ordering::Relaxed)
            })
            .confirm_force_quit({
                let cancel = cancel.clone();
                move |_, _, _| {
                    cancel.store(true, Ordering::Relaxed);
                    true
                }
            })
            .run(std::slice::from_ref(&cache));
        assert_eq!(
            result.first().map(|o| o.status),
            Some(Status::Stopped),
            "{}",
            result[0].message
        );
        assert!(server.is_running());
        assert!(paths::exists(&f.path("cache/sample")));
    }

    /// What is ticked goes, however recently it changed: a download cache changes every time its
    /// tool runs. How recent a change is only decides what the recognizers tick by default.
    #[test]
    fn recent_changes_dont_hold_an_item_back() {
        let f = Fixture::new("recent");
        f.file("cache/pip/x.bin", 1);
        f.file("mine/clip.mov", 1);
        let cache = item(
            "c",
            Some(f.path("cache/pip")),
            Tier::Regenerable,
            delete(&f.path("cache/pip")),
            true,
        );
        // A delete stands in for the Trash here, so the test leaves nothing in your Trash.
        let mine = item(
            "m",
            Some(f.path("mine")),
            Tier::Yours,
            delete(&f.path("mine")),
            false,
        );
        assert!(guards::recent_change(&f.path("cache/pip"), fmt::now()).is_some());
        let out = Executor::new(None, |_: &str| {}).run(&[cache, mine]);
        assert!(
            out.iter().all(|o| o.status == Status::Done),
            "{:?}",
            out.iter().map(|o| &o.message).collect::<Vec<_>>()
        );
        assert!(!paths::exists(&f.path("cache/pip")));
        assert!(!paths::exists(&f.path("mine")));
    }

    /// Stopped halfway through an item: what was done stays done, the rest is untouched, and it
    /// is not reported as done.
    #[test]
    fn stop_inside_an_item_is_not_done() {
        let f = Fixture::new("stopped");
        f.file("a/x.bin", 1);
        f.file("b/x.bin", 1);
        let both = item(
            "c",
            None,
            Tier::Regenerable,
            ReclaimAction::Compound {
                actions: vec![
                    delete(&f.path("a")),
                    ReclaimAction::Command {
                        argv: vec!["sleep".into(), "60".into()],
                        cwd: None,
                    },
                    delete(&f.path("b")),
                ],
            },
            true,
        );
        let stop = flag();
        let out = Executor::new(None, {
            let stop = stop.clone();
            move |line| {
                if line.contains("sleep") {
                    stop.store(true, Ordering::Relaxed);
                }
            }
        })
        .is_cancelled({
            let stop = stop.clone();
            move || stop.load(Ordering::Relaxed)
        })
        .run(std::slice::from_ref(&both));
        assert_eq!(out[0].status, Status::Stopped);
        assert!(!out[0].message.is_empty());
        assert!(!paths::exists(&f.path("a")));
        assert!(paths::exists(&f.path("b/x.bin")));

        // Stopped before the run began: nothing has an outcome, nothing is touched.
        assert!(
            Executor::new(None, |_: &str| {})
                .is_cancelled(|| true)
                .run(std::slice::from_ref(&both))
                .is_empty()
        );
        assert!(paths::exists(&f.path("b/x.bin")));
    }

    #[test]
    fn shell_run_stops_when_cancelled() {
        let stop = flag();
        {
            let stop = stop.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                stop.store(true, Ordering::Relaxed);
            });
        }
        let started = Instant::now();
        let r = shell::run_full(&["sleep".into(), "60".into()], None, 60.0, &[], &|| {
            stop.load(Ordering::Relaxed)
        });
        assert!(!r.ok());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A long `uv run` holds the cache lock: say so at once instead of waiting 5 minutes for it.
    #[test]
    fn uv_waits_for_no_one() {
        let running = [
            Program {
                pid: 7,
                command: "/bin/zsh -c uv run x".into(),
                uid: 501,
            },
            Program {
                pid: 29866,
                command: "uv run --frozen app --config config.yaml".into(),
                uid: 501,
            },
        ];
        let prune = ["uv".to_string(), "cache".into(), "prune".into()];
        assert_eq!(Executor::busy(&prune, &running).map(|p| p.pid), Some(29866));
        assert!(Executor::busy(&prune, &running[..1]).is_none()); // a shell that mentions uv
        assert!(
            Executor::busy(
                &[
                    "npm".into(),
                    "cache".into(),
                    "clean".into(),
                    "--force".into()
                ],
                &running
            )
            .is_none()
        );
        assert_eq!(
            running[1].summary(),
            "uv run --frozen app --config config.yaml"
        );
        assert_eq!(
            Program {
                pid: 1,
                command: "/Users/me/x/target/release/mytool serve --stdio".into(),
                uid: 501
            }
            .summary(),
            "mytool serve --stdio"
        );
    }

    /// npm is `#!/usr/bin/env node`; launched from Finder, the app's PATH has no node.
    #[test]
    fn scripts_find_the_interpreter_next_to_them() {
        let f = Fixture::new("scripts");
        let interp = f.text("bin/smd-fake-node", "#!/bin/sh\necho interpreter-ran\n");
        let tool = f.text("bin/tool", "#!/usr/bin/env smd-fake-node\n");
        for p in [&interp, &tool] {
            std::fs::set_permissions(p, Permissions::from_mode(0o755)).expect("chmod");
        }
        assert!(!shell::search_dirs().contains(&f.path("bin")));
        let r = shell::run(&[tool]);
        assert!(r.ok(), "{}", r.stderr);
        assert!(r.stdout.contains("interpreter-ran"));
    }
}
