//! Running other tools: `git`, `uv`, `ps`, ….

use std::collections::HashSet;
use std::io::Read;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::paths;

#[derive(Clone, Debug)]
pub struct ShellResult {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ShellResult {
    pub fn ok(&self) -> bool {
        self.status == 0
    }
}

/// PATH plus the usual Homebrew / user locations, without duplicates.
pub fn search_dirs() -> Vec<String> {
    let home = paths::home_dir();
    let extra = [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        &format!("{home}/.local/bin"),
        &format!("{home}/.cargo/bin"),
        &format!("{home}/.bun/bin"),
        "/usr/bin",
        "/bin",
        "/usr/sbin",
        "/sbin",
    ];
    let mut seen = HashSet::new();
    std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .chain(extra.iter().copied())
        .filter(|d| !d.is_empty() && seen.insert(d.to_string()))
        .map(String::from)
        .collect()
}

/// Finds an executable on PATH plus the usual Homebrew / user locations.
pub fn which(name: &str) -> Option<String> {
    if name.starts_with('/') {
        return is_executable(name).then(|| name.to_string());
    }
    search_dirs().into_iter().find_map(|d| {
        let p = paths::append(&d, name);
        is_executable(&p).then_some(p)
    })
}

fn is_executable(path: &str) -> bool {
    let Ok(md) = std::fs::metadata(path) else {
        return false;
    };
    md.is_file() && md.permissions().mode() & 0o111 != 0
}

/// PATH for a child process. An app opened from Finder only has `/usr/bin:/bin:…`, so a script
/// such as npm (`#!/usr/bin/env node`) could not find its interpreter. The tool's own folder
/// goes first: that is where its node, python… usually live.
pub fn child_path(exe: &str) -> String {
    let own = paths::deleting_last(exe);
    let own: &str = if own.is_empty() { "." } else { &own };
    std::iter::once(own.to_string())
        .chain(search_dirs().into_iter().filter(|d| d != own))
        .collect::<Vec<_>>()
        .join(":")
}

/// Runs a command and captures output. It is stopped after `timeout` seconds, or as soon as
/// `is_cancelled` says so. `env` adds to (or overrides) the inherited environment.
pub fn run(argv: &[String]) -> ShellResult {
    run_full(argv, None, 60.0, &[], &|| false)
}

pub fn run_full(
    argv: &[String],
    cwd: Option<&str>,
    timeout: f64,
    env: &[(&str, &str)],
    is_cancelled: &dyn Fn() -> bool,
) -> ShellResult {
    let Some(exe) = which(&argv[0]) else {
        return ShellResult {
            status: 127,
            stdout: String::new(),
            stderr: format!("{}: not found", argv[0]),
        };
    };
    let mut cmd = Command::new(&exe);
    cmd.args(&argv[1..])
        .env("PATH", child_path(&exe))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let Ok(mut child) = cmd.spawn() else {
        return ShellResult {
            status: 126,
            stdout: String::new(),
            stderr: format!("{}: can't run", argv[0]),
        };
    };
    // Both pipes are drained on their own threads, so a tool that talks a lot never blocks.
    let drain = |pipe: Option<Box<dyn Read + Send>>| {
        let (tx, rx) = mpsc::channel();
        if let Some(mut p) = pipe {
            std::thread::spawn(move || {
                let mut s = String::new();
                let _ = p.read_to_string(&mut s);
                let _ = tx.send(s);
            });
        }
        rx
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    );

    let deadline = Instant::now() + Duration::from_secs_f64(timeout);
    loop {
        if let Some(status) = child.try_wait().expect("wait") {
            return ShellResult {
                status: status
                    .code()
                    .unwrap_or(if status.success() { 0 } else { 1 }),
                stdout: out.recv().unwrap_or_default(),
                stderr: err.recv().unwrap_or_default(),
            };
        }
        if Instant::now() > deadline || is_cancelled() {
            stop(&mut child);
            let status = child.wait().expect("wait");
            return ShellResult {
                status: status.code().unwrap_or(1),
                stdout: out.recv().unwrap_or_default(),
                stderr: err.recv().unwrap_or_default(),
            };
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Asks the command to quit, and kills it if it hasn't two seconds later: a stopped run must
/// not keep waiting for a tool that ignores the request.
fn stop(child: &mut std::process::Child) {
    let pid = child.id() as i32;
    // SAFETY: signalling our own child.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let patience = Instant::now() + Duration::from_secs(2);
    while child.try_wait().expect("wait").is_none() && Instant::now() < patience {
        std::thread::sleep(Duration::from_millis(20));
    }
    if child.try_wait().expect("wait").is_none() {
        // SAFETY: signalling our own child.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
    }
}

/// The last part of a program's path, like `uv` or `node`.
pub fn program_name(s: &str) -> String {
    Path::new(s)
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_names_the_executable() {
        let ls = which("ls").expect("ls is on PATH");
        assert_eq!(paths::last_component(&ls), "ls");
        assert!(which("smd-no-such-tool-xyz").is_none());
        let r = run(&["ls".into(), "/".into()]);
        assert!(r.ok(), "{r:?}");
    }
}
