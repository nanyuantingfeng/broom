//! What the app and its helper agree on. The helper is a small program that runs as root, so that
//! uninstalling an app that belongs to the system needs no password each time. It does one thing:
//! move an app from /Applications to the Trash of the person who asked, stopping first what that
//! app left running in the background.
//!
//! Swift's `Privileged` is the constants and the two signing functions here; [`AppMover`] is the
//! helper's whole job, kept apart from XPC so it can be tested without root; [`app_services`] is
//! `AppServices`; [`helper_client`] is the app's side and [`helper_main`] the helper's `main`.

use std::collections::HashSet;
use std::ffi::{CStr, CString, c_char};
use std::os::darwin::fs::MetadataExt as _;
use std::os::unix::fs::MetadataExt as _;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, mpsc};
use std::time::Duration;

use block2::{Block, RcBlock};
use objc2::ffi::{free, protocol_copyMethodDescriptionList};
use objc2::rc::Retained;
use objc2::runtime::{
    AnyObject, AnyProtocol, Bool, NSObject, NSObjectProtocol, ProtocolBuilder, ProtocolObject, Sel,
};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_core_foundation::{CFDictionary, CFRetained, CFString, CFType};
use objc2_foundation::{
    NSError, NSString, NSXPCConnection, NSXPCConnectionOptions, NSXPCInterface, NSXPCListener,
    NSXPCListenerDelegate,
};
use objc2_security::{
    SecCSFlags, SecCode, SecStaticCode, errSecSuccess, kSecCSSigningInformation,
    kSecCodeInfoTeamIdentifier,
};

use crate::fmt;
use crate::sys;

pub const APP_ID: &str = "com.broom.Broom";
/// The helper's launchd label, Mach service and signing identifier.
pub const HELPER_ID: &str = "com.broom.Broom.helper";
/// In the app's `Contents/Library/LaunchDaemons`.
pub const PLIST_NAME: &str = "com.broom.Broom.helper.plist";
/// Raised when the messages change. A helper still running from before an update answers with its
/// own number, is told to quit, and launchd starts the new one.
pub const VERSION: i64 = 2;

/// The team that signed this program, or None for an unsigned or ad hoc build.
pub fn own_team() -> Option<String> {
    objc2::rc::autoreleasepool(|_| {
        let mut code: *mut SecCode = std::ptr::null_mut();
        let mut fixed: *const SecStaticCode = std::ptr::null();
        let mut info: *const CFDictionary = std::ptr::null();
        // SAFETY: each out-pointer is valid for its call, and what it received feeds the next.
        unsafe {
            if SecCode::copy_self(SecCSFlags(0), NonNull::from(&mut code)) != errSecSuccess {
                return None;
            }
            let code = CFRetained::from_raw(NonNull::new(code)?);
            if SecCode::copy_static_code(&code, SecCSFlags(0), NonNull::from(&mut fixed))
                != errSecSuccess
            {
                return None;
            }
            let fixed = CFRetained::from_raw(NonNull::new(fixed.cast_mut())?);
            if SecCode::copy_signing_information(
                &fixed,
                SecCSFlags(kSecCSSigningInformation),
                NonNull::from(&mut info),
            ) != errSecSuccess
            {
                return None;
            }
            let info = CFRetained::from_raw(NonNull::new(info.cast_mut())?);
            let team = info
                .value(kSecCodeInfoTeamIdentifier as *const CFString as *const std::ffi::c_void);
            let team = CFType::downcast_ref::<CFString>((team as *const CFType).as_ref()?)?;
            Some(team.to_string())
        }
    })
}

/// The other end must be the program `identifier`, signed by `team` with a certificate from Apple.
/// None if `team` doesn't look like a team id, so nothing odd gets into the text.
pub fn requirement(identifier: &str, team: &str) -> Option<String> {
    (team.chars().count() == 10 && team.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())).then(|| {
        format!("identifier \"{identifier}\" and anchor apple generic and certificate leaf[subject.OU] = \"{team}\"")
    })
}

/// `NSString.deletingPathExtension` of a file name ("Foo.app" → "Foo"). A name that is only an
/// extension (".app") has none.
pub fn deleting_path_extension(name: &str) -> String {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name[..dot].to_string(),
        _ => name.to_string(),
    }
}

/// The system's own words for `errno`, as `strerror` gives them.
pub fn strerror() -> String {
    // SAFETY: `strerror` returns a string that stays valid.
    unsafe { CStr::from_ptr(libc::strerror(*libc::__error())) }
        .to_string_lossy()
        .into_owned()
}

/// Why the helper didn't do what was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal(pub String);

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Refusal {}

/// The helper's whole job, kept apart from XPC so it can be tested without root.
///
/// It runs as root on a path that a program of the person's sent, so it trusts nothing about that
/// path: it must name an app directly in an applications folder (or one folder down), and the move
/// itself refuses symlinks anywhere on either path and never replaces anything.
pub struct AppMover {
    /// Where apps may be taken from.
    pub folders: Vec<String>,
    /// Apps that are never moved: Broom itself.
    pub kept_ids: HashSet<String>,
    /// Whether the person may remove apps here: Finder asks an administrator too.
    pub is_admin: Box<dyn Fn(u32) -> bool + Send + Sync>,
    pub home: Box<dyn Fn(u32) -> Option<String> + Send + Sync>,
    /// Whether the app itself is open.
    pub is_open: Box<dyn Fn(&str) -> bool + Send + Sync>,
    /// Where the system keeps launchd jobs. Those that run a program from inside the app are
    /// unloaded before it goes, and their files follow it to the Trash.
    pub daemon_folders: Vec<String>,
    pub agent_folders: Vec<String>,
}

impl Default for AppMover {
    fn default() -> AppMover {
        AppMover {
            folders: vec!["/Applications".into()],
            kept_ids: [APP_ID.to_string()].into_iter().collect(),
            is_admin: Box::new(AppMover::is_admin),
            home: Box::new(AppMover::home_dir),
            is_open: Box::new(app_services::is_open),
            daemon_folders: vec!["/Library/LaunchDaemons".into()],
            agent_folders: vec!["/Library/LaunchAgents".into()],
        }
    }
}

impl AppMover {
    /// Why `path` can't be an app this helper moves, judged from the text alone.
    pub fn shape_problem(&self, path: &str) -> Option<&'static str> {
        if !path.starts_with('/')
            || path.as_bytes().contains(&0)
            || path.len() >= libc::PATH_MAX as usize
        {
            return Some("not a full path");
        }
        let parts: Vec<&str> = path[1..].split('/').collect();
        if parts
            .iter()
            .any(|p| p.is_empty() || *p == "." || *p == "..")
        {
            return Some("not a plain path");
        }
        let Some(folder) = self
            .folders
            .iter()
            .find(|f| path.starts_with(&format!("{f}/")))
        else {
            return Some("not in an applications folder");
        };
        let rest: Vec<&str> = path[folder.len() + 1..]
            .split('/')
            .filter(|s| !s.is_empty())
            .collect();
        let (name, sub) = match rest.as_slice() {
            [name] => (*name, None),
            [sub, name] => (*name, Some(*sub)),
            _ => return Some("not an app in an applications folder"),
        };
        if !name.ends_with(".app") || name.chars().count() <= 4 || name.starts_with('.') {
            return Some("not an app");
        }
        if let Some(sub) = sub {
            // One folder down ("Adobe Photoshop/…"), but never Utilities and never inside another app.
            if sub == "Utilities" || sub.starts_with('.') || sub.ends_with(".app") {
                return Some("not an app in an applications folder");
            }
        }
        None
    }

    /// Moves the app at `path` to the Trash of user `uid`; returns where it went.
    ///
    /// An app that is open is refused. What it left running in the background (a daemon, an agent,
    /// a helper program) is stopped first: nobody can quit those by hand.
    pub fn trash(&self, path: &str, uid: u32) -> Result<String, Refusal> {
        let no = |why: &str| Err(Refusal(why.to_string()));
        if let Some(why) = self.shape_problem(path) {
            return no(why);
        }
        if uid == 0 || !(self.is_admin)(uid) {
            return no("only an administrator can remove this app");
        }

        let Ok(st) = std::fs::symlink_metadata(path) else {
            return no("no longer exists");
        };
        if st.mode() & libc::S_IFMT as u32 != libc::S_IFDIR as u32 {
            return no("not a folder");
        }
        if st.st_flags() & sys::SF_RESTRICTED != 0 {
            return no("protected by System Integrity Protection");
        }
        // iPhone and iPad apps keep their Info.plist in a wrapper.
        let info = ["/Contents/Info.plist", "/WrappedBundle/Info.plist"]
            .iter()
            .find_map(|rel| dictionary(&format!("{path}{rel}")));
        let id = info
            .as_ref()
            .and_then(|d| d.get("CFBundleIdentifier"))
            .and_then(plist::Value::as_string)
            .filter(|id| !id.is_empty());
        let Some(id) = id else {
            return no("not an app");
        };
        if self.kept_ids.contains(id) {
            return no("Broom doesn't remove itself");
        }
        if (self.is_open)(path) {
            return no("the app is open");
        }

        let Some(home) = (self.home)(uid) else {
            return no(&format!("no home folder for user {uid}"));
        };
        let bin = format!("{home}/.Trash");
        let Ok(trash) = std::fs::symlink_metadata(&bin) else {
            return no("no Trash folder");
        };
        if trash.mode() & libc::S_IFMT as u32 != libc::S_IFDIR as u32 || trash.uid() != uid {
            return no("no Trash folder");
        }
        if trash.dev() != st.dev() {
            return no("the Trash is on another disk");
        }

        let jobs = app_services::jobs(path, &self.daemon_folders, &self.agent_folders);
        let Some(left) = app_services::stop(path, &jobs, uid, 3.0) else {
            return no("can't tell what is running");
        };
        if let Some(pid) = left.first() {
            return no(&format!("couldn't stop its background program (PID {pid})"));
        }

        let file = crate::paths::last_component(path);
        let base = deleting_path_extension(file);
        // Like Finder: a second "Foo.app" in the Trash gets the time in its name.
        let mut names = vec![file.to_string(), format!("{base} {}.app", clock())];
        names.extend((2..=9).map(|n| format!("{base} {n}.app")));
        for name in names {
            let dest = format!("{bin}/{name}");
            // Never replaces what is there, and fails if any folder on either path is a symlink,
            // so nothing swapped in after the checks above can send the move somewhere else.
            if rename_exclusive(path, &dest) {
                // One that launchd started again in the moment before the move: it can't a second time.
                app_services::end(&dest, 1.0);
                // The jobs' files go with the app, or launchd would look for it at every start.
                for job in &jobs {
                    let name = crate::paths::last_component(&job.plist);
                    for n in [name.to_string(), format!("{} {name}", clock())] {
                        if rename_exclusive(&job.plist, &format!("{bin}/{n}"))
                            || errno() != libc::EEXIST
                        {
                            break;
                        }
                    }
                }
                return Ok(dest);
            }
            let e = errno();
            if e != libc::EEXIST {
                return no(&format!("rename: {} ({e})", strerror()));
            }
        }
        no("the Trash already has apps with this name")
    }

    // MARK: the real machine

    /// A member of the `admin` group.
    pub fn is_admin(uid: u32) -> bool {
        let Some(entry) = passwd(uid) else {
            return false;
        };
        let Ok(name) = CString::new(entry.name) else {
            return false;
        };
        let mut groups = [0 as libc::c_int; 128];
        let mut n = groups.len() as libc::c_int;
        // SAFETY: the group list is as long as `n` says.
        let listed = unsafe {
            libc::getgrouplist(
                name.as_ptr(),
                entry.gid as libc::c_int,
                groups.as_mut_ptr(),
                &mut n,
            )
        };
        listed >= 0 && groups[..n as usize].contains(&80)
    }

    pub fn home_dir(uid: u32) -> Option<String> {
        let dir = passwd(uid)?.dir?;
        (dir.starts_with('/') && dir.chars().count() > 1).then_some(dir)
    }
}

struct Passwd {
    name: String,
    gid: u32,
    dir: Option<String>,
}

/// What `getpwuid` says about `uid`.
fn passwd(uid: u32) -> Option<Passwd> {
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut found: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: the struct, the buffer and the out-pointer are all valid for the call.
    let r = unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut found) };
    if r != 0 || found.is_null() || pwd.pw_name.is_null() {
        return None;
    }
    // SAFETY: the strings live in `buf`, read here while it is still alive.
    unsafe {
        Some(Passwd {
            name: CStr::from_ptr(pwd.pw_name).to_string_lossy().into_owned(),
            gid: pwd.pw_gid,
            dir: (!pwd.pw_dir.is_null())
                .then(|| CStr::from_ptr(pwd.pw_dir).to_string_lossy().into_owned()),
        })
    }
}

/// The top-level dictionary of a property list file, as `NSDictionary(contentsOfFile:)` reads it.
fn dictionary(path: &str) -> Option<plist::Dictionary> {
    plist::from_file::<_, plist::Value>(path)
        .ok()?
        .into_dictionary()
}

/// Moves `from` to `to` in one `renameatx_np` that never replaces what is there and fails if any
/// folder on either path is a symlink.
fn rename_exclusive(from: &str, to: &str) -> bool {
    let (Some(from), Some(to)) = (sys::cs(from), sys::cs(to)) else {
        return false;
    };
    // SAFETY: plain syscall on valid C strings.
    unsafe {
        sys::renameatx_np(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_EXCL | sys::RENAME_NOFOLLOW_ANY,
        ) == 0
    }
}

fn errno() -> i32 {
    // SAFETY: reading the thread's own `errno`.
    unsafe { *libc::__error() }
}

/// "HH.mm.ss" now, on the person's clock: what Finder puts in the name of a second "Foo.app".
fn clock() -> String {
    let now = fmt::now();
    // SAFETY: `localtime_r` fills the caller's struct.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&(now as libc::time_t), &mut tm);
        tm
    };
    format!("{:02}.{:02}.{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// What an app leaves running after its window is closed (launchd daemons and agents, helper
/// programs), and how that is stopped before the app is uninstalled. Nobody can quit these by
/// hand, so an uninstall that waited for them would wait for ever.
///
/// The app stops what belongs to the person; the helper, as root, stops the rest.
pub mod app_services {
    use super::*;

    /// A launchd job whose program is inside the app.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct Job {
        pub label: String,
        /// Its file in a LaunchDaemons or LaunchAgents folder.
        pub plist: String,
        /// Runs for the whole system (as root, usually) rather than for the person logged in.
        pub daemon: bool,
    }

    /// The jobs in these folders that run a program from inside `app`.
    pub fn jobs(app: &str, daemons: &[String], agents: &[String]) -> Vec<Job> {
        let mut out = Vec::new();
        for (folders, daemon) in [(daemons, true), (agents, false)] {
            for folder in folders {
                let mut names: Vec<String> = std::fs::read_dir(folder)
                    .map(|rd| {
                        rd.filter_map(|e| {
                            e.ok().map(|e| e.file_name().to_string_lossy().into_owned())
                        })
                        .collect()
                    })
                    .unwrap_or_default();
                names.sort_unstable();
                for name in names.iter().filter(|n| n.ends_with(".plist")) {
                    let path = format!("{folder}/{name}");
                    let Ok(st) = std::fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if !st.file_type().is_file() || st.size() >= 1_000_000 {
                        continue;
                    }
                    let Some(d) = dictionary(&path) else { continue };
                    let Some(label) = d
                        .get("Label")
                        .and_then(plist::Value::as_string)
                        .filter(|l| is_plain(l))
                    else {
                        continue;
                    };
                    let Some(program) =
                        d.get("Program")
                            .and_then(plist::Value::as_string)
                            .or_else(|| {
                                d.get("ProgramArguments")
                                    .and_then(plist::Value::as_array)
                                    .and_then(|a| a.first())
                                    .and_then(plist::Value::as_string)
                            })
                    else {
                        continue;
                    };
                    if !program.starts_with(&format!("{app}/")) {
                        continue;
                    }
                    out.push(Job {
                        label: label.to_string(),
                        plist: path,
                        daemon,
                    });
                }
            }
        }
        out
    }

    /// A label that can only name one job when put after "system/" or "gui/501/".
    fn is_plain(label: &str) -> bool {
        !label.is_empty()
            && label.len() <= 200
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
    }

    /// Every running program's file, or None if they can't be listed.
    fn programs() -> Option<Vec<(i32, String)>> {
        let mut pids = vec![0 as libc::pid_t; 16384];
        // SAFETY: the buffer's size is passed along with it.
        let n = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                (pids.len() * std::mem::size_of::<libc::pid_t>()) as i32,
            )
        };
        if n <= 0 {
            return None;
        }
        let mut buf = vec![0u8; 4 * libc::MAXPATHLEN as usize];
        let mut out = Vec::new();
        for &pid in pids.iter().take(n as usize) {
            if pid <= 0 {
                continue;
            }
            // SAFETY: the buffer's size is passed along with it.
            let len = unsafe { sys::proc_pidpath(pid, buf.as_mut_ptr().cast(), buf.len() as u32) };
            if len > 0 {
                out.push((
                    pid,
                    String::from_utf8_lossy(&buf[..len as usize]).into_owned(),
                ));
            }
        }
        Some(out)
    }

    /// The programs running from inside `app`, or None if that can't be told.
    pub fn running(app: &str) -> Option<Vec<i32>> {
        Some(
            programs()?
                .into_iter()
                .filter(|(_, path)| path.starts_with(&format!("{app}/")))
                .map(|(pid, _)| pid)
                .collect(),
        )
    }

    /// True if the app itself is open (its main program runs), or if that can't be told. Its owner
    /// can quit it, and may have unsaved work in it: it is never stopped here.
    pub fn is_open(app: &str) -> bool {
        let Some(all) = programs() else { return true };
        let info = ["/Contents/Info.plist", "/WrappedBundle/Info.plist"]
            .iter()
            .find_map(|rel| dictionary(&format!("{app}{rel}")));
        let exe = info
            .as_ref()
            .and_then(|d| d.get("CFBundleExecutable"))
            .and_then(plist::Value::as_string)
            .filter(|e| !e.is_empty());
        match exe {
            None => all
                .iter()
                .any(|(_, path)| path.starts_with(&format!("{app}/Contents/MacOS/"))),
            Some(exe) => all
                .iter()
                .any(|(_, path)| path == &format!("{app}/Contents/MacOS/{exe}")),
        }
    }

    fn is_root() -> bool {
        // SAFETY: plain syscall.
        unsafe { libc::geteuid() == 0 }
    }

    fn launchctl(args: &[&str]) {
        if let Ok(mut p) = std::process::Command::new("/bin/launchctl")
            .args(args)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            let _ = p.wait();
        }
    }

    fn wait(seconds: f64, mut done: impl FnMut() -> bool) {
        let end = fmt::now() + seconds;
        while !done() {
            if fmt::now() >= end {
                break;
            }
            std::thread::sleep(Duration::from_micros(100_000));
        }
    }

    /// Unloads `jobs` so launchd doesn't start them again, then ends every program running from
    /// `app` that this process may end: asked first, killed after `grace` seconds. Daemons are
    /// only unloaded by root. Returns the programs still running (somebody else's, when this isn't
    /// root), or None if that can't be told.
    pub fn stop(app: &str, jobs: &[Job], uid: u32, grace: f64) -> Option<Vec<i32>> {
        for j in jobs {
            if !j.daemon {
                launchctl(&["bootout", &format!("gui/{uid}/{}", j.label)]);
            } else if is_root() {
                launchctl(&["bootout", &format!("system/{}", j.label)]);
            }
        }
        end(app, grace);
        running(app)
    }

    /// Ends the programs running from `folder` that this process may end.
    pub fn end(folder: &str, grace: f64) {
        let ours = |signum: i32| -> HashSet<i32> {
            running(folder)
                .unwrap_or_default()
                .into_iter()
                .filter(|pid| unsafe { libc::kill(*pid, signum) == 0 })
                .collect()
        };
        let gone = |pids: &HashSet<i32>| {
            pids.is_empty()
                || running(folder)
                    .unwrap_or_default()
                    .iter()
                    .all(|p| !pids.contains(p))
        };
        let asked = ours(libc::SIGTERM);
        wait(grace, || gone(&asked));
        let killed = ours(libc::SIGKILL);
        wait(2.0, || gone(&killed));
    }
}

// MARK: XPC

/// One at a time, and the place the idle timer lives.
static WORK: LazyLock<mpsc::Sender<Box<dyn FnOnce() + Send>>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::channel::<Box<dyn FnOnce() + Send>>();
    std::thread::Builder::new()
        .name("helper".into())
        .spawn(move || {
            rx.iter()
                .for_each(|job| objc2::rc::autoreleasepool(|_| job()))
        })
        .expect("helper queue");
    tx
});

static LAST_ASKED: Mutex<f64> = Mutex::new(0.0);

const IDLE: f64 = 30.0;

fn work(job: impl FnOnce() + Send + 'static) {
    let _ = WORK.send(Box::new(job));
}

/// `job` joins the queue once `delay` seconds have passed.
fn work_after(delay: f64, job: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs_f64(delay));
        work(job);
    });
}

fn asked() {
    *LAST_ASKED.lock().expect("lock") = fmt::now();
}

/// The system log: `log show --predicate 'process == "broom-helper"'` has it.
fn log(message: &str) {
    if let Ok(message) = CString::new(message) {
        // SAFETY: the format takes exactly one string, which is valid for the call.
        unsafe { libc::syslog(libc::LOG_NOTICE, c"%s".as_ptr(), message.as_ptr()) };
    }
}

/// `HelperProtocol`, built at run time because no compiler writes it for us: `hello:` answers the
/// helper's `VERSION`; `trashApp:reply:` moves an app to the caller's Trash after stopping its
/// background programs (its launchd jobs' files go to the Trash with it): `ok` false, nothing was
/// moved and `message` says why; true, `message` is where it went; `quit:` ends the helper, and
/// launchd starts it again when it is next needed.
struct HelperProtocol {
    /// Made once, for as long as the process runs.
    protocol: &'static AnyProtocol,
    /// Each message's type encoding as clang writes it for a protocol: the method's own, with each
    /// reply block's signature inside the angle brackets (`@?<v@?q>16`). `NSXPCInterface` decodes
    /// replies from that alone. They are in the order the runtime lists the methods in, and the
    /// runtime reads them through the protocol, so they are kept as long as it lives.
    encodings: Encodings,
}

/// Pointers to the extended encodings, in the order the runtime reads them. Each points at a
/// string literal, and the runtime only reads.
struct Encodings(Vec<*const c_char>);

// SAFETY: see above: immutable literals, never written through.
unsafe impl Send for Encodings {}
unsafe impl Sync for Encodings {}

fn helper_protocol() -> Option<HelperProtocol> {
    let messages: [(Sel, &CStr); 3] = [
        (sel!(hello:), c"v24@0:8@?<v@?q>16"),
        (
            sel!(trashApp:reply:),
            c"v32@0:8@\"NSString\"16@?<v@?B@\"NSString\">24",
        ),
        (sel!(quit:), c"v24@0:8@?<v@?>16"),
    ];
    let mut b = ProtocolBuilder::new(c"HelperProtocol")?;
    b.add_method_description::<(&Block<dyn Fn(i64)>,), ()>(sel!(hello:), true);
    b.add_method_description::<(&NSString, &Block<dyn Fn(Bool, NonNull<NSString>)>), ()>(
        sel!(trashApp:reply:),
        true,
    );
    b.add_method_description::<(&Block<dyn Fn()>,), ()>(sel!(quit:), true);
    let protocol = b.register();
    // SAFETY: a protocol this process made and registered, before anything else reads it.
    let encodings = unsafe { listed_encodings(protocol, &messages) }?;
    let made = HelperProtocol {
        protocol,
        encodings,
    };
    // SAFETY: same protocol, and its encodings are kept next to it for as long as it lives.
    unsafe { made.shown_to_runtime(&messages) }.then_some(made)
}

fn protocol() -> Option<&'static AnyProtocol> {
    static PROTOCOL: LazyLock<Option<HelperProtocol>> = LazyLock::new(helper_protocol);
    PROTOCOL.as_ref().map(|p| p.protocol)
}

/// Where the runtime keeps a protocol's `size`, and right after its `flags` the array of its
/// extended type strings (objc4's `protocol_t`, `runtime/objc-runtime-new.h`). No public API
/// writes that array: a compiler puts it there. What follows it in the struct is the demangled
/// name and the class properties, so no protocol is shorter than this.
const PROTOCOL_SIZE: usize = 64;
const PROTOCOL_EXTENDED_TYPES: usize = 72;
const SMALLEST_FULL_PROTOCOL: u32 = 96;

unsafe extern "C-unwind" {
    /// The extra `@encode` data XPC needs, or NULL: what `NSXPCInterface` asks the runtime for.
    #[link_name = "_protocol_getMethodTypeEncoding"]
    fn method_type_encoding(
        protocol: &AnyProtocol,
        selector: Sel,
        required: Bool,
        instance: Bool,
    ) -> *const c_char;
}

/// `messages`' encodings in the order the runtime lists `protocol`'s methods in, which is the
/// order it looks them up in. None when the protocol isn't laid out as expected, or lists other
/// methods: then nothing is touched, XPC can't use the protocol, and the helper refuses to run.
///
/// # Safety
///
/// `protocol` is a registered protocol.
unsafe fn listed_encodings(protocol: &AnyProtocol, messages: &[(Sel, &CStr)]) -> Option<Encodings> {
    let object = protocol as *const AnyProtocol as *const u8;
    // SAFETY: two words every protocol object has.
    if unsafe { object.add(PROTOCOL_SIZE).cast::<u32>().read() } < SMALLEST_FULL_PROTOCOL {
        return None;
    }
    let mut count = 0u32;
    // SAFETY: plain runtime call on a registered protocol.
    let list = unsafe {
        protocol_copyMethodDescriptionList(protocol, Bool::new(true), Bool::new(true), &mut count)
    };
    let encodings: Vec<*const c_char> = (0..count as usize)
        .filter_map(|i| {
            // SAFETY: `list` holds `count` descriptions.
            let name = unsafe { list.add(i).as_ref() }?.name;
            messages
                .iter()
                .find(|(selector, _)| Some(*selector) == name)
                .map(|(_, encoding)| encoding.as_ptr())
        })
        .collect();
    // SAFETY: the runtime's copy of the list, released as its documentation says.
    unsafe { free(list.cast()) };
    (encodings.len() == count as usize && count as usize == messages.len())
        .then_some(Encodings(encodings))
}

impl HelperProtocol {
    /// Points the runtime at the encodings and asks it for each in turn, as `NSXPCInterface`
    /// does. False when the runtime doesn't hand them back.
    ///
    /// # Safety
    ///
    /// The protocol is registered, and its encodings outlive it.
    unsafe fn shown_to_runtime(&self, messages: &[(Sel, &CStr)]) -> bool {
        let object = self.protocol as *const AnyProtocol as *mut u8;
        // SAFETY: the field is inside the object, whose size was read; the list is restored on failure.
        let slot = unsafe { object.add(PROTOCOL_EXTENDED_TYPES).cast::<*mut *const c_char>() };
        let prev = unsafe { slot.read() };
        unsafe { slot.write(self.encodings.0.as_ptr() as *mut _) };
        let ok = messages.iter().all(|(selector, encoding)| {
            // SAFETY: the same runtime call `NSXPCInterface` makes.
            let found = unsafe {
                method_type_encoding(self.protocol, *selector, Bool::new(true), Bool::new(true))
            };
            // SAFETY: a string the runtime hands out, or NULL.
            !found.is_null() && unsafe { CStr::from_ptr(found) } == *encoding
        });
        if !ok {
            // SAFETY: restore previous pointer before `self.encodings` is dropped so the runtime
            // never holds a dangling pointer into freed memory.
            unsafe { slot.write(prev) };
        }
        ok
    }
}

/// The protocol as an `NSXPCInterface`: None when the runtime wouldn't take it.
fn interface() -> Option<Retained<NSXPCInterface>> {
    // SAFETY: every method of the protocol takes only strings and blocks, which XPC carries.
    protocol().map(|protocol| unsafe { NSXPCInterface::interfaceWithProtocol(protocol) })
}

/// A reply block on its way to the queue. XPC's reply blocks are made to be called from any thread
/// (they are `@Sendable` in the protocol's language).
struct Reply<F: ?Sized>(RcBlock<F>);

unsafe impl<F: ?Sized> Send for Reply<F> {}

impl<F: block2::BlockFn + ?Sized> Reply<F> {
    /// The reply reaches the caller whatever thread this runs on.
    fn call(self, args: F::Args) {
        self.0.call(args);
    }
}

struct HandlerIvars {
    uid: u32,
}

define_class!(
    // SAFETY:
    // - NSObject does not have any subclassing requirements.
    // - Handler does not implement Drop.
    // - The ivar is a plain integer, shared freely between threads.
    #[unsafe(super(NSObject))]
    #[ivars = HandlerIvars]
    struct Handler;

    unsafe impl NSObjectProtocol for Handler {}

    impl Handler {
        #[unsafe(method(hello:))]
        fn hello(&self, reply: &Block<dyn Fn(i64)>) {
            let reply = Reply(reply.copy());
            work(move || {
                asked();
                reply.call((VERSION,));
            });
        }

        #[unsafe(method(trashApp:reply:))]
        fn trash_app(&self, path: &NSString, reply: &Block<dyn Fn(Bool, NonNull<NSString>)>) {
            let path = path.to_string();
            let uid = self.ivars().uid;
            let reply = Reply(reply.copy());
            work(move || {
                asked();
                let result = AppMover::default().trash(&path, uid);
                asked();
                let (ok, text) = match result {
                    Ok(dest) => {
                        log(&format!("moved {path} to {dest} for user {uid}"));
                        (true, dest)
                    }
                    Err(why) => {
                        log(&format!("did not move {path} for user {uid}: {why}"));
                        (false, why.0)
                    }
                };
                let text = NSString::from_str(&text);
                reply.call((Bool::new(ok), NonNull::from(&*text)));
            });
        }

        #[unsafe(method(quit:))]
        fn quit(&self, reply: &Block<dyn Fn()>) {
            let reply = Reply(reply.copy());
            work(move || {
                reply.call(());
                // After the reply is on its way.
                work_after(0.1, || std::process::exit(0));
            });
        }
    }
);

impl Handler {
    fn new(uid: u32) -> Retained<Self> {
        let this = Self::alloc().set_ivars(HandlerIvars { uid });
        // SAFETY: NSObject's initializer, on an instance whose ivars are all set.
        unsafe { msg_send![super(this), init] }
    }
}

define_class!(
    // SAFETY:
    // - NSObject does not have any subclassing requirements.
    // - ListenerDelegate does not implement Drop.
    #[unsafe(super(NSObject))]
    struct ListenerDelegate;

    unsafe impl NSObjectProtocol for ListenerDelegate {}

    unsafe impl NSXPCListenerDelegate for ListenerDelegate {
        #[unsafe(method(listener:shouldAcceptNewConnection:))]
        fn should_accept(&self, _listener: &NSXPCListener, c: &NSXPCConnection) -> bool {
            let Some(interface) = interface() else {
                return Bool::new(false);
            };
            c.setExportedInterface(Some(&interface));
            // The user the system says is on the other end, not one the caller names.
            let handler = Handler::new(unsafe { msg_send![c, effectiveUserIdentifier] });
            // SAFETY: the handler has every method of the interface's protocol.
            unsafe { c.setExportedObject(Some(&handler)) };
            c.resume();
            true
        }
    }
);

/// Answers whatever connects to `listener` the way the helper does.
fn serve(listener: &NSXPCListener) {
    static DELEGATE: LazyLock<Retained<ListenerDelegate>> = LazyLock::new(|| {
        let this = ListenerDelegate::alloc().set_ivars(());
        // SAFETY: NSObject's initializer on an instance with no ivars.
        unsafe { msg_send![super(this), init] }
    });
    // The listener holds its delegate weakly: the static keeps it alive.
    listener.setDelegate(Some(ProtocolObject::from_ref(&**DELEGATE)));
    listener.resume();
}

/// The helper's `main`: never returns. launchd starts it as root when the app connects, and it
/// quits once nobody has asked for anything for a while.
pub fn helper_main() -> ! {
    // Only Broom signed by the team that signed this helper may connect; the system checks
    // every message against it. A helper with no team can't tell who is calling, so it won't run.
    let Some(rule) = own_team().and_then(|team| requirement(APP_ID, &team)) else {
        log("not signed by a team: refusing to run");
        std::process::exit(1);
    };
    // Nothing could be asked for without it: the runtime wouldn't take the protocol.
    if interface().is_none() {
        log("can't describe the helper's protocol: refusing to run");
        std::process::exit(1);
    }
    let listener = NSXPCListener::initWithMachServiceName(
        NSXPCListener::alloc(),
        &NSString::from_str(HELPER_ID),
    );
    listener.setConnectionCodeSigningRequirement(&NSString::from_str(&rule));
    serve(&listener);
    std::thread::sleep(Duration::from_secs_f64(IDLE));
    loop {
        if fmt::now() - *LAST_ASKED.lock().expect("lock") > IDLE {
            std::process::exit(0);
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

/// The app's side: asks the helper to move an app. Blocks until it answers.
pub mod helper_client {
    use super::*;

    /// How long `hello` waits for the helper, and `trash_app` for the move.
    pub const HELLO_TIMEOUT: f64 = 10.0;
    pub const TRASH_TIMEOUT: f64 = 60.0;

    /// The helper is a system service. Tests run one of their own as the current user: these are
    /// the options it is looked up with (`NSXPCConnectionOptions`).
    pub static LOOKUP: AtomicUsize = AtomicUsize::new(NSXPCConnectionOptions::Privileged.0);

    /// Where the first answer wins: a reply, or the connection failing.
    #[derive(Clone)]
    struct Answer(mpsc::Sender<(bool, String)>);

    impl Answer {
        fn set(&self, ok: bool, message: String) {
            let _ = self.0.send((ok, message));
        }
    }

    fn connect() -> Option<Retained<NSXPCConnection>> {
        // Only the helper this team signed is talked to; an unsigned build has no helper.
        let team = own_team()?;
        let rule = requirement(HELPER_ID, &team)?;
        let c = NSXPCConnection::initWithMachServiceName_options(
            NSXPCConnection::alloc(),
            &NSString::from_str(HELPER_ID),
            NSXPCConnectionOptions(LOOKUP.load(Ordering::Relaxed)),
        );
        let interface = interface()?;
        c.setRemoteObjectInterface(Some(&interface));
        c.setCodeSigningRequirement(&NSString::from_str(&rule));
        c.resume();
        Some(c)
    }

    /// A connection to `listener`, as tests make one to a helper of their own.
    #[cfg(test)]
    fn connected(listener: &NSXPCListener) -> Option<Retained<NSXPCConnection>> {
        let c = NSXPCConnection::initWithListenerEndpoint(
            NSXPCConnection::alloc(),
            &listener.endpoint(),
        );
        let interface = interface()?;
        c.setRemoteObjectInterface(Some(&interface));
        c.resume();
        Some(c)
    }

    /// The type of each block XPC is handed, as clang writes it for a block literal: XPC reads it
    /// off the block, and refuses one without. A block's arguments are counted from the block itself.
    struct FailedReply;
    // SAFETY: `fn(NonNull<NSError>)`, a block taking an NSError pointer.
    unsafe impl block2::ManualBlockEncoding for FailedReply {
        type Arguments = (NonNull<NSError>,);
        type Return = ();
        const ENCODING_CSTR: &'static CStr = c"v16@?0@\"NSError\"8";
    }

    struct VersionReply;
    // SAFETY: `fn(i64)`, a block taking an NSInteger.
    unsafe impl block2::ManualBlockEncoding for VersionReply {
        type Arguments = (i64,);
        type Return = ();
        const ENCODING_CSTR: &'static CStr = c"v16@?0q8";
    }

    struct TrashReply;
    // SAFETY: `fn(Bool, NonNull<NSString>)`, a block taking a BOOL and an NSString pointer.
    unsafe impl block2::ManualBlockEncoding for TrashReply {
        type Arguments = (Bool, NonNull<NSString>);
        type Return = ();
        const ENCODING_CSTR: &'static CStr = c"v20@?0B8@\"NSString\"12";
    }

    struct QuitReply;
    // SAFETY: `fn()`, a block taking nothing.
    unsafe impl block2::ManualBlockEncoding for QuitReply {
        type Arguments = ();
        type Return = ();
        const ENCODING_CSTR: &'static CStr = c"v8@?0";
    }

    /// `defer { c.invalidate() }`.
    struct Invalidate(Retained<NSXPCConnection>);

    impl Drop for Invalidate {
        fn drop(&mut self) {
            self.0.invalidate();
        }
    }

    fn ask(
        c: &NSXPCConnection,
        timeout: f64,
        call: impl FnOnce(&AnyObject, &Answer),
    ) -> (bool, String) {
        let (tx, rx) = mpsc::channel();
        let answer = Answer(tx);
        let failed = {
            let answer = answer.clone();
            RcBlock::with_encoding::<_, _, _, FailedReply>(move |error: NonNull<NSError>| {
                // SAFETY: XPC hands the handler a real error object.
                answer.set(
                    false,
                    format!(
                        "helper: {}",
                        unsafe { error.as_ref() }.localizedDescription()
                    ),
                );
            })
        };
        let proxy = c.remoteObjectProxyWithErrorHandler(&failed);
        call(&proxy, &answer);
        rx.recv_timeout(Duration::from_secs_f64(timeout))
            .unwrap_or_else(|_| {
                (
                    false,
                    format!("the helper didn't answer in {} s", timeout as i64),
                )
            })
    }

    fn ask_hello(proxy: &AnyObject, reply: &Block<dyn Fn(i64)>) {
        // SAFETY: the proxy takes the protocol's `hello:`, a reply block.
        unsafe {
            let _: () = msg_send![proxy, hello: reply];
        }
    }

    fn ask_trash(
        proxy: &AnyObject,
        path: &NSString,
        reply: &Block<dyn Fn(Bool, NonNull<NSString>)>,
    ) {
        // SAFETY: the proxy takes the protocol's `trashApp:reply:`, a string and a reply block.
        unsafe {
            let _: () = msg_send![proxy, trashApp: path, reply: reply];
        }
    }

    fn ask_quit(proxy: &AnyObject, reply: &Block<dyn Fn()>) {
        // SAFETY: the proxy takes the protocol's `quit:`, a reply block.
        unsafe {
            let _: () = msg_send![proxy, quit: reply];
        }
    }

    /// The running helper's version, or why it can't be reached. A helper left running from before
    /// an update is told to quit, and the new one is asked.
    pub fn hello(timeout: f64) -> Result<i64, Refusal> {
        objc2::rc::autoreleasepool(|_| {
            let mut last = "helper: this build is not signed".to_string();
            for attempt in 0..2 {
                let Some(c) = connect() else { break };
                let _invalidate = Invalidate(c.clone());
                let (ok, text) = ask(&c, timeout, |proxy, answer| {
                    let answer = answer.clone();
                    ask_hello(
                        proxy,
                        &RcBlock::with_encoding::<_, _, _, VersionReply>(move |version: i64| {
                            answer.set(true, version.to_string())
                        }),
                    );
                });
                if !ok {
                    last = text;
                    break;
                }
                if text.trim().parse::<i64>() == Ok(VERSION) {
                    return Ok(VERSION);
                }
                last = format!("helper: version {text}, expected {VERSION}");
                if attempt != 0 {
                    break;
                }
                let _ = ask(&c, 2.0, |proxy, answer| {
                    let answer = answer.clone();
                    ask_quit(
                        proxy,
                        &RcBlock::with_encoding::<_, _, _, QuitReply>(move || {
                            answer.set(true, String::new())
                        }),
                    );
                });
                std::thread::sleep(Duration::from_secs_f64(0.5));
            }
            Err(Refusal(last))
        })
    }

    /// None once the app at `path` is in the Trash; otherwise why it isn't.
    pub fn trash_app(path: &str, timeout: f64) -> Option<String> {
        if let Err(why) = hello(HELLO_TIMEOUT) {
            return Some(why.0);
        }
        objc2::rc::autoreleasepool(|_| {
            let Some(c) = connect() else {
                return Some("helper: this build is not signed".to_string());
            };
            let _invalidate = Invalidate(c.clone());
            let (ok, text) = ask(&c, timeout, |proxy, answer| {
                let answer = answer.clone();
                let reply = RcBlock::with_encoding::<_, _, _, TrashReply>(
                    move |ok: Bool, message: NonNull<NSString>| {
                        // SAFETY: XPC hands the reply a real string.
                        answer.set(ok.as_bool(), unsafe { message.as_ref() }.to_string());
                    },
                );
                ask_trash(proxy, &NSString::from_str(path), &reply);
            });
            (!ok).then_some(text)
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// The helper's protocol end to end through XPC, on a listener of this process's own: the
        /// real one only takes a connection signed by the team that signed the helper.
        #[test]
        fn answers_through_xpc() {
            let listener = NSXPCListener::anonymousListener();
            serve(&listener);
            let c = connected(&listener).expect("protocol");
            let _invalidate = Invalidate(c.clone());
            let (ok, text) = ask(&c, 10.0, |proxy, answer| {
                let answer = answer.clone();
                ask_hello(
                    proxy,
                    &RcBlock::with_encoding::<_, _, _, VersionReply>(move |version: i64| {
                        answer.set(true, version.to_string())
                    }),
                );
            });
            assert!(ok, "{text}");
            assert_eq!(text.parse::<i64>(), Ok(VERSION));
            let (ok, why) = ask(&c, 10.0, |proxy, answer| {
                let answer = answer.clone();
                ask_trash(
                    proxy,
                    &NSString::from_str("/elsewhere/Foo.app"),
                    &RcBlock::with_encoding::<_, _, _, TrashReply>(
                        move |ok: Bool, message: NonNull<NSString>| {
                            // SAFETY: XPC hands the reply a real string.
                            answer.set(ok.as_bool(), unsafe { message.as_ref() }.to_string());
                        },
                    ),
                );
            });
            assert!(!ok);
            assert_eq!(why, "not in an applications folder");
        }

        /// This test program is signed ad hoc at most, so it has no team and no helper to talk to.
        #[test]
        fn an_unsigned_build_has_no_helper() {
            assert_eq!(own_team(), None);
            let unsigned = "helper: this build is not signed";
            assert_eq!(hello(10.0), Err(Refusal(unsigned.into())));
            assert_eq!(
                trash_app("/Applications/Foo.app", 10.0),
                Some(unsigned.into())
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    use objc2_core_foundation::CFString;
    use objc2_security::{SecCSFlags, SecRequirement, errSecSuccess};

    use super::*;
    use crate::guards;
    use crate::model::{ReclaimAction, ReclaimItem, Tier};
    use crate::reclaim::{Executor, Status};

    /// A name no other scratch folder has.
    fn unique() -> String {
        static N: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("{nanos:x}-{}", N.fetch_add(1, Ordering::Relaxed))
    }

    fn uid() -> u32 {
        // SAFETY: plain syscall.
        unsafe { libc::getuid() }
    }

    fn exists(path: &str) -> bool {
        std::fs::symlink_metadata(path).is_ok()
    }

    fn write_plist(path: &str, entries: &[(&str, plist::Value)]) {
        let mut dict = plist::Dictionary::new();
        for (key, value) in entries {
            dict.insert(key.to_string(), value.clone());
        }
        plist::to_file_xml(path, &plist::Value::Dictionary(dict)).expect("write the plist");
    }

    /// A made-up /Applications and home, with no symlink on the way (`/var` is one).
    struct World {
        root: String,
    }

    impl World {
        fn new() -> World {
            let tmp = std::env::temp_dir().join(format!("smd-priv-{}", unique()));
            std::fs::create_dir_all(&tmp).expect("mkdir");
            let root = std::fs::canonicalize(&tmp)
                .expect("realpath")
                .to_string_lossy()
                .into_owned();
            let world = World { root };
            for d in [world.apps(), world.bin()] {
                std::fs::create_dir_all(d).expect("mkdir");
            }
            world
        }

        fn apps(&self) -> String {
            format!("{}/Applications", self.root)
        }

        fn home(&self) -> String {
            format!("{}/home", self.root)
        }

        fn bin(&self) -> String {
            format!("{}/.Trash", self.home())
        }

        fn daemons(&self) -> String {
            format!("{}/LaunchDaemons", self.root)
        }

        fn app(&self, rel: &str, id: &str) -> String {
            let p = format!("{}/{}", self.apps(), rel);
            std::fs::create_dir_all(format!("{p}/Contents/MacOS")).expect("mkdir");
            write_plist(
                &format!("{p}/Contents/Info.plist"),
                &[("CFBundleIdentifier", id.into())],
            );
            p
        }

        fn mover(&self, admin: bool) -> AppMover {
            let home = self.home();
            AppMover {
                folders: vec![self.apps()],
                is_admin: Box::new(move |_| admin),
                home: Box::new(move |_| Some(home.clone())),
                daemon_folders: vec![self.daemons()],
                agent_folders: Vec::new(),
                ..AppMover::default()
            }
        }

        /// Starts a program whose file is inside the app, like a daemon the app installed.
        fn run(&self, rel: &str, app: &str) -> Running {
            let exe = format!("{app}/{rel}");
            std::fs::create_dir_all(crate::paths::deleting_last(&exe)).expect("mkdir");
            std::fs::copy(std::env::current_exe().expect("this program"), &exe).expect("copy");
            let child = Command::new(&exe)
                .arg(sleeper_test())
                .args(["--exact", "--ignored"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("start the copy");
            Running(Some(child))
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// How the test runner names `sleeper`, to start a copy of this program on that test alone.
    fn sleeper_test() -> String {
        format!(
            "{}::sleeper",
            module_path!()
                .split_once("::")
                .map_or(module_path!(), |(_, path)| path)
        )
    }

    /// A copy of this test program, waiting where it was started until it is stopped.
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

        fn wait(&mut self) {
            if let Some(mut child) = self.0.take() {
                let _ = child.wait();
            }
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.terminate();
        }
    }

    /// Not a test: a copy of this program is the "background program" the tests below start and
    /// stop, run on this test alone. Not a copy of /bin/sleep: macOS kills a copy of a system
    /// program started from somewhere else (its launch constraints), at least when the tests run
    /// from a launchd job, and protects a bundle whose program Apple signed.
    #[test]
    #[ignore = "waits for ever: it is what the other tests start and stop"]
    fn sleeper() {
        loop {
            std::thread::park();
        }
    }

    #[test]
    fn moves_an_app_to_the_trash() {
        let world = World::new();
        let app = world.app("Foo.app", "com.example.app");
        let dest = world.mover(true).trash(&app, uid()).expect("moved");
        assert_eq!(dest, format!("{}/Foo.app", world.bin()));
        assert!(!exists(&app));
        assert!(exists(&format!("{dest}/Contents/Info.plist")));
        // One folder down counts too.
        let inner = world.app("Vendor/Bar.app", "com.example.app");
        assert_eq!(
            world.mover(true).trash(&inner, uid()),
            Ok(format!("{}/Bar.app", world.bin()))
        );
    }

    #[test]
    fn never_replaces_what_is_in_the_trash() {
        let world = World::new();
        let first = world.app("Foo.app", "com.example.app");
        world.mover(true).trash(&first, uid()).expect("moved");
        std::fs::write(format!("{}/Foo.app/mark", world.bin()), "old").expect("write");
        let second = world.app("Foo.app", "com.example.app");
        let dest = world.mover(true).trash(&second, uid()).expect("moved");
        assert_ne!(dest, format!("{}/Foo.app", world.bin()));
        assert!(
            dest.starts_with(&format!("{}/Foo ", world.bin())) && dest.ends_with(".app"),
            "{dest}"
        );
        assert!(exists(&format!("{}/Foo.app/mark", world.bin())));
    }

    #[test]
    fn only_apps_in_an_applications_folder() {
        let m = AppMover::default();
        assert_eq!(m.shape_problem("/Applications/Foo.app"), None);
        assert_eq!(
            m.shape_problem("/Applications/Adobe Photoshop/Photoshop.app"),
            None
        );
        for bad in [
            "/Applications",
            "/Applications/",
            "/Applications/Foo",
            "/Applications/.app",
            "/Applications/.Hidden.app",
            "/Applications/Utilities/Terminal.app",
            "/Applications/Foo.app/Contents/Helpers/Bar.app",
            "/Applications/a/b/Foo.app",
            "/Applications/../Library/Foo.app",
            "/Applications/./Foo.app",
            "/Applications//Foo.app",
            "/Applications/Foo.app/",
            "Applications/Foo.app",
            "/Library/Foo.app",
            "/System/Applications/Mail.app",
            "/Users/someone/Applications/Foo.app",
            "/ApplicationsX/Foo.app",
            "/Applications/Foo.app\0/x",
            "",
        ] {
            assert_ne!(m.shape_problem(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn refuses_what_it_should() {
        let world = World::new();
        let app = world.app("Foo.app", "com.example.app");
        let refused =
            |r: Result<String, Refusal>, part: &str| r.is_err_and(|why| why.0.contains(part));
        assert!(refused(
            world.mover(false).trash(&app, uid()),
            "administrator"
        ));
        assert!(refused(world.mover(true).trash(&app, 0), "administrator"));
        assert!(refused(
            world
                .mover(true)
                .trash(&format!("{}/Gone.app", world.apps()), uid()),
            "no longer exists"
        ));
        // Not an app inside, Broom itself, a plain file.
        std::fs::create_dir_all(format!("{}/Empty.app", world.apps())).expect("mkdir");
        assert!(refused(
            world
                .mover(true)
                .trash(&format!("{}/Empty.app", world.apps()), uid()),
            "not an app"
        ));
        let me = world.app("Me.app", APP_ID);
        assert!(refused(world.mover(true).trash(&me, uid()), "itself"));
        std::fs::write(format!("{}/File.app", world.apps()), "x").expect("write");
        assert!(refused(
            world
                .mover(true)
                .trash(&format!("{}/File.app", world.apps()), uid()),
            "not a folder"
        ));
        // The Trash must be the person's own real folder.
        assert!(refused(
            world.mover(true).trash(&app, uid() + 1),
            "no Trash"
        ));
        assert!(exists(&app));
    }

    /// An app that is open is the person's to quit. What it left running in the background
    /// nobody can quit: that is stopped, and its launchd job goes to the Trash with the app.
    #[test]
    fn stops_background_programs_but_not_an_open_app() {
        let world = World::new();
        let app = world.app("Foo.app", "com.example.app");
        write_plist(
            &format!("{app}/Contents/Info.plist"),
            &[
                ("CFBundleIdentifier", "com.example.app".into()),
                ("CFBundleExecutable", "Foo".into()),
            ],
        );
        std::fs::create_dir_all(world.daemons()).expect("mkdir");
        write_plist(
            &format!("{}/sec.plist", world.daemons()),
            &[
                ("Label", "com.example.daemon".into()),
                (
                    "ProgramArguments",
                    plist::Value::Array(vec![
                        format!("{app}/Contents/Resources/bin/daemon").into(),
                        "/sub".into(),
                    ]),
                ),
            ],
        );
        // Somebody else's job, and one whose label could name more than a job: both stay.
        write_plist(
            &format!("{}/other.plist", world.daemons()),
            &[
                ("Label", "com.other.daemon".into()),
                (
                    "Program",
                    format!("{}/Foo.app.other/x", world.apps()).into(),
                ),
            ],
        );
        write_plist(
            &format!("{}/odd.plist", world.daemons()),
            &[
                ("Label", "a/../b".into()),
                (
                    "Program",
                    format!("{app}/Contents/Resources/bin/daemon").into(),
                ),
            ],
        );
        assert_eq!(
            app_services::jobs(&app, std::slice::from_ref(&world.daemons()), &[]),
            vec![app_services::Job {
                label: "com.example.daemon".into(),
                plist: format!("{}/sec.plist", world.daemons()),
                daemon: true
            }]
        );

        let mut main = world.run("Contents/MacOS/Foo", &app);
        let mut daemon = world.run("Contents/Resources/bin/daemon", &app);
        assert!(app_services::is_open(&app));
        if let Err(why) = world.mover(true).trash(&app, uid()) {
            assert!(why.0.contains("open"), "{why}");
        } else {
            panic!("moved an app that is open");
        }
        assert!(daemon.is_running() && exists(&app));

        main.terminate();
        assert!(!app_services::is_open(&app));
        assert_eq!(app_services::running(&app), Some(vec![daemon.pid()]));
        let dest = world.mover(true).trash(&app, uid()).expect("moved");
        daemon.wait();
        assert!(!exists(&app) && exists(&dest));
        assert!(
            !exists(&format!("{}/sec.plist", world.daemons()))
                && exists(&format!("{}/sec.plist", world.bin()))
        );
        assert!(
            exists(&format!("{}/other.plist", world.daemons()))
                && exists(&format!("{}/odd.plist", world.daemons()))
        );
    }

    /// Uninstalling stops what the app left running; without the helper, a service that runs
    /// as somebody else keeps the app where it is, and the message says what to turn on.
    #[test]
    fn executor_stops_background_programs_when_uninstalling() {
        let world = World::new();
        // Not Foo.app: the test above runs Foo.app's main program meanwhile, and a program
        // from any Foo.app counts as this one's (App Translocation runs apps from elsewhere).
        let app = world.app("Bar.app", "com.example.app");
        let data = format!("{}/data", world.root);
        std::fs::create_dir_all(&data).expect("mkdir");
        // A delete stands in for the Trash here, so the test leaves nothing in your Trash.
        let mut uninstall = ReclaimItem::new(
            "u",
            "u",
            Some(app.clone()),
            1,
            None,
            Tier::Yours,
            ReclaimAction::DeleteAll {
                paths: vec![app.clone(), data.clone()],
            },
            None,
            "",
            false,
        );
        uninstall.app = Some(app.clone());
        let mut caches = ReclaimItem::new(
            "c",
            "c",
            None,
            1,
            None,
            Tier::Regenerable,
            ReclaimAction::DeleteAll {
                paths: vec![data.clone()],
            },
            None,
            "",
            false,
        );
        caches.app = Some(app.clone());
        let mut daemon = world.run("Contents/Resources/bin/daemon", &app);
        let mut ex = Executor::new(None, |_: &str| {}).agent_folders(Vec::new());
        // Its caches alone are no reason to stop anything.
        assert_eq!(
            ex.run(std::slice::from_ref(&caches))[0].status,
            Status::Skipped
        );
        assert!(daemon.is_running());
        let out = ex.run(std::slice::from_ref(&uninstall));
        assert_eq!(out[0].status, Status::Done, "{}", out[0].message);
        daemon.wait();
        assert!(!exists(&app) && !exists(&data));

        // Root's daemon, as `ps` would show it.
        let theirs = [guards::Program {
            pid: 826,
            command: format!("{app}/Contents/Resources/bin/ctEAO /subclient"),
            uid: 0,
        }];
        assert_eq!(guards::programs_in_app(&app, &theirs).len(), 1);
        assert!(guards::main_program_of_app(&app, &theirs).is_none());
        let open = [guards::Program {
            pid: 9,
            command: "/Applications/Foo.app/Contents/MacOS/Foo -psn".into(),
            uid: 501,
        }];
        assert_eq!(
            guards::main_program_of_app("/Applications/Foo.app", &open).map(|p| p.pid),
            Some(9)
        );
        let listed = guards::running_programs().expect("ps");
        assert!(
            listed
                .iter()
                .any(|g| g.pid == std::process::id() as i32 && g.uid == uid())
        );
        assert!(listed.iter().any(|g| g.pid == 1 && g.uid == 0));
    }

    #[test]
    fn symlinks_are_never_followed() {
        let world = World::new();
        // The app is a symlink to a real app somewhere else.
        let real = format!("{}/elsewhere/Real.app", world.root);
        std::fs::create_dir_all(format!("{real}/Contents")).expect("mkdir");
        write_plist(
            &format!("{real}/Contents/Info.plist"),
            &[("CFBundleIdentifier", "com.example.real".into())],
        );
        std::os::unix::fs::symlink(&real, format!("{}/Link.app", world.apps())).expect("symlink");
        assert!(
            world
                .mover(true)
                .trash(&format!("{}/Link.app", world.apps()), uid())
                .is_err()
        );
        assert!(exists(&real));

        // A folder on the way is a symlink: the checks pass through it, the move must not.
        std::os::unix::fs::symlink(
            format!("{}/elsewhere", world.root),
            format!("{}/Vendor", world.apps()),
        )
        .expect("symlink");
        assert!(
            world
                .mover(true)
                .trash(&format!("{}/Vendor/Real.app", world.apps()), uid())
                .is_err()
        );
        assert!(exists(&real));

        // The Trash is a symlink to somewhere else.
        let app = world.app("Foo.app", "com.example.app");
        std::fs::remove_dir(world.bin()).expect("rmdir");
        std::fs::create_dir_all(format!("{}/target", world.root)).expect("mkdir");
        std::os::unix::fs::symlink(format!("{}/target", world.root), world.bin()).expect("symlink");
        assert!(world.mover(true).trash(&app, uid()).is_err());
        assert!(exists(&app));
        assert_eq!(
            std::fs::read_dir(format!("{}/target", world.root))
                .expect("read")
                .count(),
            0
        );
    }

    #[test]
    fn requirement_only_takes_a_team_id() {
        assert_eq!(
            requirement(APP_ID, "B075MU65E3"),
            Some("identifier \"com.broom.Broom\" and anchor apple generic and certificate leaf[subject.OU] = \"B075MU65E3\"".to_string())
        );
        for bad in [
            "",
            "short",
            "b075mu65e3",
            "B075MU65E3\" or \"",
            "B075MU65E3X",
        ] {
            assert_eq!(requirement(APP_ID, bad), None, "{bad:?}");
        }
        // The requirement must be one the system can read.
        let text = requirement(HELPER_ID, "B075MU65E3").expect("a team id");
        let mut parsed: *mut SecRequirement = std::ptr::null_mut();
        // SAFETY: the out-pointer is valid for the call.
        let status = unsafe {
            SecRequirement::create_with_string(
                &CFString::from_str(&text),
                SecCSFlags(0),
                NonNull::from(&mut parsed),
            )
        };
        assert_eq!(status, errSecSuccess);
    }

    /// The executor asks the helper only for an app it couldn't move itself, and goes on to
    /// Finder when the helper can't either.
    #[test]
    fn executor_asks_the_helper_for_an_app_it_cannot_move() {
        let world = World::new();
        // A folder nobody may write to makes `trashItem` fail, like an app that belongs to root.
        let locked = format!("{}/locked", world.root);
        let app = format!("{locked}/Foo.app");
        std::fs::create_dir_all(&app).expect("mkdir");
        std::fs::set_permissions(&app, Permissions::from_mode(0o555)).expect("chmod");
        std::fs::set_permissions(&locked, Permissions::from_mode(0o555)).expect("chmod");
        struct Unlock(String);
        impl Drop for Unlock {
            fn drop(&mut self) {
                let _ = std::fs::set_permissions(&self.0, Permissions::from_mode(0o755));
            }
        }
        let _unlock = Unlock(locked.clone());

        let calls = Arc::new(Mutex::new(Vec::new()));
        let item = ReclaimItem::new(
            "t",
            "t",
            Some(app.clone()),
            1,
            None,
            Tier::Yours,
            ReclaimAction::Trash { path: app.clone() },
            None,
            "",
            false,
        );
        // The helper "moves" it: the executor believes that only if the app is gone.
        let to_move = app.clone();
        let recorded = calls.clone();
        let ex = Executor::new(None, |_: &str| {}).elevate(move |path: &str| {
            recorded.lock().expect("lock").push(path.to_string());
            let _ = std::fs::set_permissions(&locked, Permissions::from_mode(0o755));
            let _ = std::fs::set_permissions(&to_move, Permissions::from_mode(0o755));
            let _ = std::fs::remove_dir_all(&to_move);
            None
        });
        let out = {
            let mut ex = ex;
            ex.run(std::slice::from_ref(&item))
        };
        assert_eq!(*calls.lock().expect("lock"), vec![app.clone()]);
        assert_eq!(out.first().map(|o| o.status), Some(Status::Done));
    }
}
