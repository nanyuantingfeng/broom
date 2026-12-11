//! Self-update from GitHub Releases: finding the newest release, downloading and checking it,
//! and swapping the app for it.

use std::ffi::{CStr, CString, c_char};
use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::ptr::NonNull;
use std::time::Duration;

use objc2_core_foundation::{CFError, CFRetained, CFString, CFURL, Type};
use objc2_foundation::{NSFileManager, NSSearchPathDirectory, NSSearchPathDomainMask, NSURL};
use objc2_security::{
    SecCSFlags, SecCode, SecCopyErrorMessageString, SecRequirement, SecStaticCode, errSecSuccess,
    kSecCSCheckAllArchitectures, kSecCSCheckNestedCode, kSecCSStrictValidate,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::fmt::l;
use crate::{paths, plist_util, shell, sys};

unsafe extern "C" {
    /// The process's environment, which `posix_spawn` hands to the new program.
    static environ: *mut *mut c_char;
}

/// `POSIX_SPAWN_SETSID`, which the `libc` crate leaves out.
const POSIX_SPAWN_SETSID: i16 = 0x0400;

/// A version like 0.4.1. A leading "v" is allowed (tags); anything else, betas included, isn't a version.
#[derive(Clone, Debug)]
pub struct AppVersion {
    pub parts: Vec<i64>,
}

impl AppVersion {
    pub fn new(text: &str) -> Option<AppVersion> {
        let t = text.strip_prefix('v').unwrap_or(text);
        let mut parts = Vec::new();
        for p in t.split('.') {
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            parts.push(p.parse().ok()?);
        }
        if parts.is_empty() {
            return None;
        }
        Some(AppVersion { parts })
    }
}

/// 0.5 and 0.5.0 are the same version.
impl PartialEq for AppVersion {
    fn eq(&self, other: &AppVersion) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for AppVersion {}

impl PartialOrd for AppVersion {
    fn partial_cmp(&self, other: &AppVersion) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for AppVersion {
    fn cmp(&self, other: &AppVersion) -> std::cmp::Ordering {
        for i in 0..self.parts.len().max(other.parts.len()) {
            let x = self.parts.get(i).copied().unwrap_or(0);
            let y = other.parts.get(i).copied().unwrap_or(0);
            if x != y {
                return x.cmp(&y);
            }
        }
        std::cmp::Ordering::Equal
    }
}

impl fmt::Display for AppVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, part) in self.parts.iter().enumerate() {
            if i > 0 {
                f.write_str(".")?;
            }
            write!(f, "{part}")?;
        }
        Ok(())
    }
}

/// The newest release on GitHub, with the two files an update needs.
#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub version: AppVersion,
    /// The release's GitHub page, for its notes.
    pub page: String,
    pub published: Option<f64>,
    /// `Broom-<version>.zip`: the stapled app.
    pub archive: String,
    pub archive_name: String,
    /// `SHA256SUMS`.
    pub checksums: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum UpdateError {
    Http(i32),
    NoRelease,
    MissingAsset(String),
    Checksum,
    Unpack(String),
    Signature(String),
    WrongApp(String),
    CannotReplace(String),
    /// What the original lets through as some other error: the network's own failure, a damaged
    /// answer, a file that couldn't be created or moved.
    Other(String),
}

impl UpdateError {
    pub fn error_description(&self) -> String {
        match self {
            UpdateError::Http(403 | 429) => l(
                "GitHub 暂时拒绝了请求（访问太频繁），稍后再试。",
                "GitHub turned the request down for now (too many requests). Try again later.",
            ),
            UpdateError::Http(code) => l(
                &format!("GitHub 返回了 HTTP {code}。"),
                &format!("GitHub answered with HTTP {code}."),
            ),
            UpdateError::NoRelease => l(
                "GitHub 上没有可用的正式版本。",
                "GitHub has no usable release.",
            ),
            UpdateError::MissingAsset(name) => l(
                &format!("这个版本缺少 {name}，没法自动更新。"),
                &format!("The release has no {name}, so it can't be installed automatically."),
            ),
            UpdateError::Checksum => l(
                "下载的文件和 SHA256SUMS 对不上，已丢弃。",
                "The download doesn't match SHA256SUMS and was thrown away.",
            ),
            UpdateError::Unpack(m) => l(
                &format!("解压失败：{m}"),
                &format!("Couldn't unpack the update: {m}"),
            ),
            UpdateError::Signature(m) => l(
                &format!("新版本的签名校验没通过，没有安装：{m}"),
                &format!("The new version failed the signature check and wasn't installed: {m}"),
            ),
            UpdateError::WrongApp(m) => l(
                &format!("下载到的不是预期的 Broom 版本：{m}"),
                &format!("The download isn't the expected Broom version: {m}"),
            ),
            UpdateError::CannotReplace(m) => m.clone(),
            UpdateError::Other(m) => m.clone(),
        }
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.error_description())
    }
}

impl std::error::Error for UpdateError {}

/// The literals behind the repository links: `concat!` takes literals only.
macro_rules! literal {
    (repository) => {
        "nanyuantingfeng/broom"
    };
}

pub const REPOSITORY: &str = literal!(repository);
pub const BUNDLE_ID: &str = "com.broom.Broom";

pub const RELEASES_PAGE: &str = concat!(
    "https://github.com/",
    literal!(repository),
    "/releases/latest"
);
const LATEST_API: &str = concat!(
    "https://api.github.com/repos/",
    literal!(repository),
    "/releases/latest"
);

fn valid_team_id(team: &str) -> bool {
    team.len() == 10
        && team
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// Code-signing requirement for a Developer ID Application build of Broom signed by `team`.
fn developer_id_requirement(team: &str) -> Option<String> {
    valid_team_id(team).then(|| {
        format!(
            "identifier \"{BUNDLE_ID}\" and anchor apple generic \
             and certificate 1[field.1.2.840.113635.100.6.2.6] \
             and certificate leaf[field.1.2.840.113635.100.6.1.13] \
             and certificate leaf[subject.OU] = \"{team}\""
        )
    })
}

/// What a new version must satisfy: this app, signed with `team`'s Developer ID, and notarized by Apple.
pub fn requirement_for_team(team: &str) -> Option<String> {
    developer_id_requirement(team).map(|r| format!("{r} and notarized"))
}

/// Team ID expected on downloaded updates: `BROOM_TEAM_ID` if pinned at build time, otherwise the
/// running binary's own Apple Team Identifier (None for unsigned or ad-hoc builds).
fn expected_team() -> Option<String> {
    if let Some(pinned) = option_env!("BROOM_TEAM_ID").filter(|s| !s.is_empty()) {
        return valid_team_id(pinned).then(|| pinned.to_string());
    }
    crate::privileged::own_team().filter(|t| valid_team_id(t))
}

// MARK: finding

/// The newest published release (GitHub's "latest" skips drafts and pre-releases).
pub fn latest(user_agent: &str) -> Result<Release, UpdateError> {
    let mut response = get(
        LATEST_API,
        user_agent,
        Some("application/vnd.github+json"),
        Duration::from_secs(30),
    )?;
    let data = body(&mut response)?;
    check(&response)?;
    parse(&data)
}

fn parse(data: &[u8]) -> Result<Release, UpdateError> {
    #[derive(Deserialize)]
    struct Asset {
        name: String,
        browser_download_url: String,
    }
    #[derive(Deserialize)]
    struct Body {
        tag_name: String,
        html_url: String,
        published_at: Option<String>,
        draft: Option<bool>,
        prerelease: Option<bool>,
        assets: Vec<Asset>,
    }
    let b: Body = serde_json::from_slice(data).map_err(|e| UpdateError::Other(e.to_string()))?;

    // The original's JSON decoder refuses the whole release over a date it can't read.
    let published = match b.published_at.as_deref() {
        Some(text) => Some(iso8601(text).ok_or_else(|| not_a_date(text))?),
        None => None,
    };
    if b.draft == Some(true) || b.prerelease == Some(true) {
        return Err(UpdateError::NoRelease);
    }
    let version = AppVersion::new(&b.tag_name).ok_or(UpdateError::NoRelease)?;
    let plain = b.tag_name.strip_prefix('v').unwrap_or(&b.tag_name);
    let name = format!("Broom-{plain}.zip");
    let zip = b
        .assets
        .iter()
        .find(|a| a.name == name)
        .ok_or_else(|| UpdateError::MissingAsset(name.clone()))?;
    let sums = b
        .assets
        .iter()
        .find(|a| a.name == "SHA256SUMS")
        .ok_or_else(|| UpdateError::MissingAsset("SHA256SUMS".into()))?;
    // The page is opened in the browser and the files are downloaded: GitHub over HTTPS only.
    if !(on_github(&b.html_url)
        && on_github(&zip.browser_download_url)
        && on_github(&sums.browser_download_url))
    {
        return Err(UpdateError::NoRelease);
    }
    Ok(Release {
        version,
        page: b.html_url,
        published,
        archive: zip.browser_download_url.clone(),
        archive_name: name,
        checksums: sums.browser_download_url.clone(),
    })
}

/// Whether `url` is on GitHub over HTTPS, judged as `URL` judges it: scheme and host as written,
/// the host with its `%41`-style escapes decoded.
fn on_github(url: &str) -> bool {
    let scheme: String = url
        .bytes()
        .take_while(|b| b.is_ascii_alphanumeric() || b"+-.".contains(b))
        .map(char::from)
        .collect();
    let Some(after_scheme) = url[scheme.len()..].strip_prefix(':') else {
        return false;
    };
    if scheme != "https" {
        return false;
    }
    let Some(authority) = after_scheme.strip_prefix("//") else {
        return false;
    };
    let authority = authority.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let (host, port) = match host_port.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (host_port, None),
    };
    // A port that is neither empty nor digits leaves `URL(string:)` with no URL at all.
    port.is_none_or(|p| p.is_empty() || p.bytes().all(|b| b.is_ascii_digit()))
        && percent_decoded(host) == "github.com"
}

fn percent_decoded(s: &str) -> String {
    let b = s.as_bytes();
    let hex = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let (Some(high), Some(low)) = (hex(b[i + 1]), hex(b[i + 2]))
        {
            out.push(high * 16 + low);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A release's `published_at` ("2026-11-08T10:00:00Z") as unix seconds. The system's ISO 8601 reader
/// is lenient: a field may run past its end (February 30th, hour 25), but the month may not.
fn iso8601(text: &str) -> Option<f64> {
    let b = text.as_bytes();
    let digits = |bytes: &[u8]| -> Option<i64> {
        if bytes.is_empty() || !bytes.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(bytes).ok()?.parse().ok()
    };
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let year = digits(&b[0..4])?;
    let month = digits(&b[5..7])?;
    let day = digits(&b[8..10])?;
    let hour = digits(&b[11..13])?;
    let minute = digits(&b[14..16])?;
    let second = digits(&b[17..19])?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let rest = text[19..].trim_end();
    let (rest, fraction) = match rest.strip_prefix('.') {
        Some(f) => {
            let n = f.bytes().take_while(u8::is_ascii_digit).count();
            (&f[n..], Some(&f[..n]))
        }
        None => (rest, None),
    };
    let zone = rest.as_bytes();
    let offset = match zone.first() {
        Some(b'Z') if zone.len() == 1 => 0,
        Some(b'+') | Some(b'-') => {
            let hours = digits(zone.get(1..3)?)?;
            let minutes = match zone.get(3..) {
                Some([]) => 0,
                Some([b':', m, n]) | Some([m, n]) => digits(&[*m, *n])?,
                _ => return None,
            };
            let offset = (hours * 60 + minutes) * 60;
            if zone[0] == b'-' { -offset } else { offset }
        }
        _ => return None,
    };
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = (year - 1900) as i32;
    tm.tm_mon = (month - 1) as i32;
    tm.tm_mday = day as i32;
    tm.tm_hour = hour as i32;
    tm.tm_min = minute as i32;
    tm.tm_sec = second as i32;
    // SAFETY: plain call on a caller-owned struct.
    let seconds = unsafe { libc::timegm(&mut tm) };
    let fraction = match fraction {
        Some(f) => f.parse::<f64>().ok()? / 10f64.powi(f.len() as i32),
        None => 0.0,
    };
    Some(seconds as f64 + fraction - offset as f64)
}

/// What the original's JSON decoder says of a date it can't read.
fn not_a_date(text: &str) -> UpdateError {
    UpdateError::Other(format!(
        "Expected date string to be ISO8601-formatted: {text}"
    ))
}

// MARK: downloading

/// Downloads the release's app archive into `dir` and checks it against SHA256SUMS.
/// A good copy already there is reused.
pub fn download(r: &Release, dir: &str, user_agent: &str) -> Result<String, UpdateError> {
    std::fs::create_dir_all(dir).map_err(other)?;
    let mut response = get(&r.checksums, user_agent, None, Duration::from_secs(60))?;
    let sums = body(&mut response)?;
    check(&response)?;
    let Some(expected) = checksum(&String::from_utf8_lossy(&sums), &r.archive_name) else {
        return Err(UpdateError::MissingAsset(format!(
            "SHA256SUMS: {}",
            r.archive_name
        )));
    };
    let dest = paths::append(dir, &r.archive_name);
    if paths::exists(&dest) && sha256(&dest).ok().as_deref() == Some(expected.as_str()) {
        return Ok(dest);
    }

    let tmp = format!("{dest}.{}.download", std::process::id());
    let saved = save(&r.archive, &tmp, &expected, user_agent).and_then(|()| {
        remove_path(&dest);
        std::fs::rename(&tmp, &dest).map_err(other)
    });
    // Whatever happened, the partial download goes.
    remove_path(&tmp);
    saved.map(|()| dest)
}

/// Fetches `url` into `to` and checks the file against `expected`.
fn save(url: &str, to: &str, expected: &str, user_agent: &str) -> Result<(), UpdateError> {
    let mut file = File::create(to).map_err(other)?;
    let mut response = get(url, user_agent, None, Duration::from_secs(60))?;
    std::io::copy(&mut response.body_mut().as_reader(), &mut file).map_err(other)?;
    check(&response)?;
    if sha256(to).map_err(other)? != expected {
        return Err(UpdateError::Checksum);
    }
    Ok(())
}

/// The hash SHA256SUMS lists for `name` (lines are "<hash>  <name>").
fn checksum(sums: &str, name: &str) -> Option<String> {
    let newline = |c: char| {
        matches!(
            c,
            '\n' | '\u{b}' | '\u{c}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}'
        )
    };
    for line in sums.split(newline).filter(|line| !line.is_empty()) {
        let f: Vec<&str> = line.split(' ').filter(|f| !f.is_empty()).collect();
        if f.len() == 2
            && (f[1] == name || f[1].strip_prefix('*') == Some(name))
            && f[0].chars().count() == 64
        {
            return Some(f[0].to_lowercase());
        }
    }
    None
}

/// A file's SHA-256, as lowercase hex.
fn sha256(path: &str) -> std::io::Result<String> {
    let mut hasher = Sha256::new();
    std::io::copy(&mut File::open(path)?, &mut hasher)?;
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn check(response: &ureq::http::Response<ureq::Body>) -> Result<(), UpdateError> {
    let status = response.status().as_u16();
    if (200..300).contains(&status) {
        Ok(())
    } else {
        Err(UpdateError::Http(status as i32))
    }
}

/// One GET, as URLSession makes it for the original: with the app's user agent, giving up when
/// nothing has arrived for `timeout` seconds (a request's `timeoutInterval`), however long the
/// whole answer takes.
fn get(
    url: &str,
    user_agent: &str,
    accept: Option<&str>,
    timeout: Duration,
) -> Result<ureq::http::Response<ureq::Body>, UpdateError> {
    let mut request = ureq::get(url).header("User-Agent", user_agent);
    if let Some(accept) = accept {
        request = request.header("Accept", accept);
    }
    request
        .config()
        .http_status_as_error(false)
        .timeout_connect(Some(timeout))
        .timeout_per_read(Some(timeout))
        .build()
        .call()
        .map_err(|e| UpdateError::Other(e.to_string()))
}

fn body(response: &mut ureq::http::Response<ureq::Body>) -> Result<Vec<u8>, UpdateError> {
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .read_to_end(&mut bytes)
        .map_err(|e| UpdateError::Other(e.to_string()))?;
    Ok(bytes)
}

fn other(e: std::io::Error) -> UpdateError {
    UpdateError::Other(e.to_string())
}

/// `strerror(code)`.
fn strerror(code: i32) -> String {
    // SAFETY: strerror returns a static string.
    unsafe { CStr::from_ptr(libc::strerror(code)) }
        .to_string_lossy()
        .into_owned()
}

// MARK: checking

/// Unpacks the archive on the same volume as `installed` (so installing is one rename)
/// and checks the app inside. The caller deletes the returned app's folder when done.
pub fn unpack(archive: &str, version: &AppVersion, installed: &str) -> Result<String, UpdateError> {
    let dir = replacement_directory(installed)?;
    let unpacked = check_unpacked(archive, &dir, version);
    if unpacked.is_err() {
        remove_path(&dir);
    }
    unpacked
}

fn check_unpacked(archive: &str, dir: &str, version: &AppVersion) -> Result<String, UpdateError> {
    let ditto = [
        "/usr/bin/ditto".to_string(),
        "-x".into(),
        "-k".into(),
        archive.to_string(),
        dir.to_string(),
    ];
    let r = shell::run_full(&ditto, None, 120.0, &[], &|| false);
    if !r.ok() {
        return Err(UpdateError::Unpack(r.stderr.trim().to_string()));
    }
    let names = std::fs::read_dir(dir)
        .and_then(|rd| rd.collect::<std::io::Result<Vec<_>>>())
        .map_err(other)?;
    let mut apps = Vec::new();
    for name in names
        .iter()
        .map(|e| e.file_name().to_string_lossy().into_owned())
    {
        if name.ends_with(".app") {
            apps.push(name);
        }
    }
    if apps.len() != 1 {
        let count = apps.len();
        return Err(UpdateError::WrongApp(l(
            &format!("压缩包里有 {count} 个 app"),
            &format!("the archive holds {count} apps"),
        )));
    }
    let app = paths::append(dir, &apps[0]);
    let kind = std::fs::symlink_metadata(&app).map_err(other)?;
    if !kind.is_dir() || kind.file_type().is_symlink() {
        return Err(UpdateError::WrongApp(apps[0].clone()));
    }
    verify(&app, version)?;
    Ok(app)
}

/// The item-replacement directory Foundation makes for `installed`: a new, empty folder on its volume.
fn replacement_directory(installed: &str) -> Result<String, UpdateError> {
    let url = NSURL::from_file_path(installed)
        .ok_or_else(|| UpdateError::Other(format!("no file URL for {installed}")))?;
    NSFileManager::defaultManager()
        .URLForDirectory_inDomain_appropriateForURL_create_error(
            NSSearchPathDirectory::ItemReplacementDirectory,
            NSSearchPathDomainMask::UserDomainMask,
            Some(&url),
            true,
        )
        .map_err(|e| UpdateError::Other(e.localizedDescription().to_string()))
        .and_then(|dir| {
            dir.to_file_path()
                .map(|p| p.to_string_lossy().into_owned())
                .ok_or_else(no_path)
        })
}

fn no_path() -> UpdateError {
    UpdateError::Other("the item-replacement directory has no path".into())
}

/// The app must be Broom at exactly `version`, signed with the project's Developer ID,
/// notarized, and unmodified (every file, every architecture, nested code included).
pub fn verify(app: &str, version: &AppVersion) -> Result<(), UpdateError> {
    let requirement = expected_team()
        .and_then(|team| requirement_for_team(&team))
        .ok_or_else(|| {
            UpdateError::Signature(l(
                "当前构建未包含开发者团队签名",
                "current build is not signed with a Developer ID team",
            ))
        })?;
    check_signature(app, &requirement)?;
    let info = plist_util::load(Path::new(&paths::append(app, "Contents/Info.plist")));
    if !matches!(info, Some(plist_util::Plist::Dict(_))) {
        return Err(UpdateError::WrongApp("Info.plist".into()));
    }
    let string = |key: &str| {
        info.as_ref()
            .and_then(|i| i.get(key))
            .and_then(plist_util::Plist::as_str)
    };
    let identifier = string("CFBundleIdentifier");
    if identifier != Some(BUNDLE_ID) {
        return Err(UpdateError::WrongApp(identifier.unwrap_or("?").to_string()));
    }
    let found = string("CFBundleShortVersionString").and_then(AppVersion::new);
    if found.as_ref().is_none_or(|f| f != version) {
        let found = found.map(|f| f.to_string()).unwrap_or_else(|| "?".into());
        return Err(UpdateError::WrongApp(l(
            &format!("版本是 {found}，应为 {version}"),
            &format!("version {found}, expected {version}"),
        )));
    }
    Ok(())
}

fn check_signature(app: &str, requirement: &str) -> Result<(), UpdateError> {
    let no_readable = || UpdateError::Signature(l("读不出签名", "no readable signature"));
    let Some(url) = CFURL::from_file_path(app) else {
        return Err(no_readable());
    };
    let text = CFString::from_str(requirement);
    let mut code_ptr: *const SecStaticCode = std::ptr::null();
    let mut req_ptr: *mut SecRequirement = std::ptr::null_mut();
    // SAFETY: `url` and `text` are valid for the calls. Both out-parameters are valid pointers to
    // null values, and hold references the caller owns (+1) afterwards, which `created` takes over.
    let code = unsafe {
        let made = SecStaticCode::create_with_path(
            &url,
            SecCSFlags::empty(),
            NonNull::from(&mut code_ptr),
        );
        created(made, code_ptr.cast_mut())
    }
    .ok_or_else(no_readable)?;
    let req = unsafe {
        let made = SecRequirement::create_with_string(
            &text,
            SecCSFlags::empty(),
            NonNull::from(&mut req_ptr),
        );
        created(made, req_ptr)
    }
    .ok_or(UpdateError::Signature("requirement".into()))?;
    let flags = SecCSFlags::from_bits_retain(
        kSecCSCheckAllArchitectures | kSecCSCheckNestedCode | kSecCSStrictValidate,
    );
    let mut error: *mut CFError = std::ptr::null_mut();
    // SAFETY: `code`, `req` and `error` are valid for the call.
    let status = unsafe { code.check_validity_with_errors(flags, Some(&req), &mut error) };
    if status != errSecSuccess {
        // The error object is only released.
        drop(unsafe { created(errSecSuccess, error) });
        // SAFETY: the reserved argument is null.
        let why = unsafe { SecCopyErrorMessageString(status, std::ptr::null_mut()) }
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("OSStatus {status}"));
        return Err(UpdateError::Signature(why));
    }
    Ok(())
}

/// What a Security call reported through `slot`: None when it failed or left nothing behind.
/// `status` is the call's result and comes first, so that the call is made before `slot` is read.
///
/// # Safety
///
/// `slot` is a valid pointer, to null or to a reference the caller owns.
unsafe fn created<T: Type>(status: i32, slot: *mut T) -> Option<CFRetained<T>> {
    // SAFETY: the caller vouches for the reference in `slot`, when there is one.
    (status == errSecSuccess)
        .then(|| NonNull::new(slot).map(|ptr| unsafe { CFRetained::from_raw(ptr) }))
        .flatten()
}

/// True when this process is a release build: signed with the project's Developer ID.
/// Xcode builds aren't, and never replace themselves.
pub fn is_release_build() -> bool {
    let Some(req_text) = expected_team().and_then(|team| developer_id_requirement(&team)) else {
        return false;
    };
    let text = CFString::from_str(&req_text);
    let mut me_ptr: *mut SecCode = std::ptr::null_mut();
    let mut req_ptr: *mut SecRequirement = std::ptr::null_mut();
    // SAFETY: `text` is valid for the call. Both out-parameters are valid pointers to null values,
    // and hold references the caller owns afterwards, which `created` takes over.
    unsafe {
        let made = SecCode::copy_self(SecCSFlags::empty(), NonNull::from(&mut me_ptr));
        let me = created(made, me_ptr);
        let made = SecRequirement::create_with_string(
            &text,
            SecCSFlags::empty(),
            NonNull::from(&mut req_ptr),
        );
        let req = created(made, req_ptr);
        match (me, req) {
            (Some(me), Some(req)) => {
                me.check_validity(SecCSFlags::empty(), Some(&req)) == errSecSuccess
            }
            _ => false,
        }
    }
}

// MARK: installing

/// Why the app at `installed` can't replace itself, or None when it can.
pub fn blocker(installed: &str) -> Option<String> {
    if installed.contains("/AppTranslocation/") || volume_is_read_only(installed) {
        return Some(l(
            "Broom 正从磁盘映像或隔离位置运行。先把它拖进「应用程序」文件夹，之后它就能自己更新。",
            "Broom is running from a disk image or a quarantined location. Move it into Applications; from there it can update itself.",
        ));
    }
    let parent = paths::deleting_last(installed);
    let writable =
        |p: &str| sys::cs(p).is_some_and(|p| unsafe { libc::access(p.as_ptr(), libc::W_OK) } == 0);
    if !writable(&parent) || !writable(installed) {
        return Some(l(
            &format!("没有权限替换 {installed}。请从 GitHub 下载新版本手动安装。"),
            &format!(
                "No permission to replace {installed}. Download the new version from GitHub instead."
            ),
        ));
    }
    None
}

fn volume_is_read_only(path: &str) -> bool {
    let Some(p) = sys::cs(path) else { return false };
    // SAFETY: valid path and output struct.
    unsafe {
        let mut st: libc::statfs = std::mem::zeroed();
        libc::statfs(p.as_ptr(), &mut st) == 0 && st.f_flags & libc::MNT_RDONLY as u32 != 0
    }
}

/// Puts `new` where `installed` is: the two folders trade places in one rename, so a complete app
/// is there at every moment. The old version, now at `new`'s path, is deleted.
pub fn swap(new: &str, installed: &str) -> Result<(), UpdateError> {
    // SAFETY: valid C strings; errno is read before anything else runs.
    let failure = unsafe {
        match (sys::cs(new), sys::cs(installed)) {
            (Some(n), Some(i))
                if sys::renamex_np(n.as_ptr(), i.as_ptr(), libc::RENAME_SWAP) == 0 =>
            {
                None
            }
            // A path with a NUL byte in it can't be renamed either.
            _ => Some(std::io::Error::last_os_error()),
        }
    };
    if let Some(e) = failure {
        let why = strerror(e.raw_os_error().unwrap_or(0));
        return Err(UpdateError::CannotReplace(l(
            &format!("替换 {installed} 失败：{why}"),
            &format!("Couldn't replace {installed}: {why}"),
        )));
    }
    remove_path(new);
    Ok(())
}

/// Unpacks, checks and installs the archive over `installed`.
pub fn install(archive: &str, version: &AppVersion, installed: &str) -> Result<(), UpdateError> {
    if let Some(why) = blocker(installed) {
        return Err(UpdateError::CannotReplace(why));
    }
    // Someone may have put a newer copy there by hand since this one was downloaded.
    if let Some(on_disk) = installed_version(installed)
        && version <= &on_disk
    {
        return Err(UpdateError::CannotReplace(l(
            &format!("{installed} 已经是 {on_disk} 版。"),
            &format!("{installed} is already version {on_disk}."),
        )));
    }
    let app = unpack(archive, version, installed)?;
    let swapped = swap(&app, installed);
    remove_path(&paths::deleting_last(&app));
    swapped
}

fn installed_version(app: &str) -> Option<AppVersion> {
    plist_util::string(
        &paths::append(app, "Contents/Info.plist"),
        "CFBundleShortVersionString",
    )
    .and_then(|v| AppVersion::new(&v))
}

/// Opens `app` once this process has exited. The waiting shell runs in its own session,
/// so it outlives the app's launchd job.
pub fn relaunch(app: &str, arguments: &[String]) -> Result<(), UpdateError> {
    const SCRIPT: &str = r#"pid=$1; app=$2; shift 2; i=0; while kill -0 "$pid" 2>/dev/null && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done; exec /usr/bin/open -a "$app" "$@""#;
    let mut argv = vec![
        "/bin/sh".to_string(),
        "-c".into(),
        SCRIPT.into(),
        "sh".into(),
        std::process::id().to_string(),
        app.to_string(),
    ];
    if !arguments.is_empty() {
        argv.push("--args".into());
        argv.extend(arguments.iter().cloned());
    }
    spawn_detached(&argv).map(|_| ())
}

/// Starts `argv` in a new session with stdio on /dev/null and no other inherited descriptors.
fn spawn_detached(argv: &[String]) -> Result<i32, UpdateError> {
    let cargs: Vec<CString> = argv
        .iter()
        .map(|a| sys::cs(a).unwrap_or_default())
        .collect();
    let mut pointers: Vec<*mut c_char> = cargs.iter().map(|c| c.as_ptr() as *mut c_char).collect();
    pointers.push(std::ptr::null_mut());
    // SAFETY: the attribute object and the file-actions object are initialized before use and
    // destroyed after; both arrays hold valid, NUL-terminated C strings.
    unsafe {
        let mut attr: libc::posix_spawnattr_t = std::ptr::null_mut();
        libc::posix_spawnattr_init(&mut attr);
        libc::posix_spawnattr_setflags(
            &mut attr,
            POSIX_SPAWN_SETSID | libc::POSIX_SPAWN_CLOEXEC_DEFAULT as i16,
        );
        let mut files: libc::posix_spawn_file_actions_t = std::ptr::null_mut();
        libc::posix_spawn_file_actions_init(&mut files);
        libc::posix_spawn_file_actions_addopen(
            &mut files,
            0,
            c"/dev/null".as_ptr(),
            libc::O_RDONLY,
            0,
        );
        libc::posix_spawn_file_actions_addopen(
            &mut files,
            1,
            c"/dev/null".as_ptr(),
            libc::O_WRONLY,
            0,
        );
        libc::posix_spawn_file_actions_addopen(
            &mut files,
            2,
            c"/dev/null".as_ptr(),
            libc::O_WRONLY,
            0,
        );
        let mut pid: libc::pid_t = 0;
        let rc = libc::posix_spawn(
            &mut pid,
            cargs[0].as_ptr(),
            &files,
            &attr,
            pointers.as_ptr(),
            environ,
        );
        libc::posix_spawn_file_actions_destroy(&mut files);
        libc::posix_spawnattr_destroy(&mut attr);
        if rc != 0 {
            let why = strerror(rc);
            return Err(UpdateError::CannotReplace(l(
                &format!("没能重新打开：{why}"),
                &format!("Couldn't relaunch: {why}"),
            )));
        }
        Ok(pid)
    }
}

// MARK: housekeeping

/// Deletes downloaded archives that aren't newer than `current`.
pub fn prune_downloads(dir: &str, current: &AppVersion) {
    let entries = std::fs::read_dir(dir).and_then(|rd| rd.collect::<std::io::Result<Vec<_>>>());
    let Ok(entries) = entries else { return };
    for name in entries
        .iter()
        .map(|e| e.file_name().to_string_lossy().into_owned())
    {
        let v = name
            .strip_prefix("Broom-")
            .and_then(|s| s.strip_suffix(".zip"))
            .and_then(AppVersion::new);
        if v.is_none_or(|v| v <= *current) {
            remove_path(&paths::append(dir, &name));
        }
    }
}

/// What `FileManager.removeItem` does: a file, a link or a folder tree goes. A failure is ignored.
fn remove_path(path: &str) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir_all(path);
    } else {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    /// A folder of its own under the temporary directory, removed with it.
    struct Fixture {
        root: PathBuf,
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let unique = format!(
                "{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            );
            let root = std::env::temp_dir()
                .join("smd-tests")
                .join(unique)
                .join(name);
            std::fs::create_dir_all(&root).expect("fixture folder");
            Fixture { root }
        }

        fn path(&self, rel: &str) -> String {
            self.root.join(rel).to_string_lossy().into_owned()
        }

        fn file(&self, rel: &str, text: &str) -> String {
            let p = self.path(rel);
            std::fs::create_dir_all(Path::new(&p).parent().expect("parent")).expect("folder");
            std::fs::write(&p, text).expect("write");
            p
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.root.parent().expect("parent"));
        }
    }

    fn version(s: &str) -> AppVersion {
        AppVersion::new(s).expect("version")
    }

    fn release(tag: &str, prerelease: bool, assets: &[&str]) -> Vec<u8> {
        let list = assets
            .iter()
            .map(|a| format!(r#"{{"name":"{a}","size":10,"browser_download_url":"https://github.com/nanyuantingfeng/broom/releases/download/{tag}/{a}"}}"#))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            r#"{{"tag_name":"{tag}","name":"Broom","draft":false,"prerelease":{prerelease},
             "published_at":"2026-11-08T10:00:00Z","html_url":"https://github.com/nanyuantingfeng/broom/releases/tag/{tag}",
             "body":"notes","assets":[{list}]}}"#
        )
        .into_bytes()
    }

    /// The property list `NSDictionary.write` would leave behind.
    fn plist(pairs: &[(&str, &str)]) -> Vec<u8> {
        let mut dict = plist::Dictionary::new();
        for (key, value) in pairs {
            dict.insert(key.to_string(), plist::Value::from(*value));
        }
        let mut bytes = Vec::new();
        plist::to_writer_xml(&mut bytes, &dict).expect("plist");
        bytes
    }

    /// What `FileManager.contentsOfDirectory(atPath:)` lists.
    fn list(dir: &str) -> Vec<String> {
        std::fs::read_dir(dir)
            .expect("read folder")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn versions_compare_by_number() {
        assert_eq!(version("v0.4.1"), version("0.4.1"));
        assert_eq!(version("0.5"), version("0.5.0"));
        assert!(version("0.4.10") > version("0.4.9"));
        assert!(version("1.0.0") > version("0.99.99"));
        assert!(version("0.5.0") > version("0.4.1"));
        assert_eq!(version("v0.4.1").to_string(), "0.4.1");
        for bad in ["", "v", "0.5.0-beta", "0..1", "1.x", "-1.0", "0.5 "] {
            assert!(AppVersion::new(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn picks_the_app_archive_and_checksums() {
        let r = parse(&release(
            "v0.5.0",
            false,
            &[
                "SHA256SUMS",
                "broom-0.5.0-macos.zip",
                "Broom-0.5.0.dmg",
                "Broom-0.5.0.zip",
            ],
        ))
        .expect("release");
        assert_eq!(r.version, version("0.5.0"));
        assert_eq!(r.archive_name, "Broom-0.5.0.zip");
        assert_eq!(paths::last_component(&r.archive), "Broom-0.5.0.zip");
        assert_eq!(paths::last_component(&r.checksums), "SHA256SUMS");
        assert!(r.published.is_some());
    }

    #[test]
    fn refuses_releases_it_cant_install() {
        assert_eq!(
            parse(&release(
                "v0.5.0",
                false,
                &["SHA256SUMS", "Broom-0.5.0.dmg"]
            )),
            Err(UpdateError::MissingAsset("Broom-0.5.0.zip".into()))
        );
        assert_eq!(
            parse(&release("v0.5.0", false, &["Broom-0.5.0.zip"])),
            Err(UpdateError::MissingAsset("SHA256SUMS".into()))
        );
        assert_eq!(
            parse(&release(
                "v0.5.0",
                true,
                &["SHA256SUMS", "Broom-0.5.0.zip"]
            )),
            Err(UpdateError::NoRelease)
        );
        assert_eq!(
            parse(&release(
                "v0.6.0-beta.1",
                false,
                &["SHA256SUMS", "Broom-0.6.0-beta.1.zip"]
            )),
            Err(UpdateError::NoRelease)
        );
    }

    #[test]
    fn takes_links_from_github_only() {
        let json = String::from_utf8(release(
            "v0.5.0",
            false,
            &["SHA256SUMS", "Broom-0.5.0.zip"],
        ))
        .expect("utf8");
        let json = json.replace(
            r#""html_url":"https://github.com"#,
            r#""html_url":"http://example.com"#,
        );
        assert_eq!(parse(json.as_bytes()), Err(UpdateError::NoRelease));
    }

    #[test]
    fn never_installs_over_the_same_or_a_newer_copy() {
        let fx = Fixture::new("neverInstallsOverTheSameOrANewerCopy");
        let installed = fx.path("Applications/Broom.app");
        std::fs::create_dir_all(paths::append(&installed, "Contents")).expect("folder");
        std::fs::write(
            paths::append(&installed, "Contents/Info.plist"),
            plist(&[("CFBundleShortVersionString", "0.6.0")]),
        )
        .expect("write");
        let archive = fx.path("Broom-0.5.1.zip");
        assert!(matches!(
            install(&archive, &version("0.5.1"), &installed),
            Err(UpdateError::CannotReplace(_))
        ));
        assert_eq!(installed_version(&installed), Some(version("0.6.0")));
    }

    /// A minimal app bundle, ad-hoc signed: valid code, but not ours.
    fn ad_hoc_app(fx: &Fixture, version: &str) -> String {
        let app = fx.path("Broom.app");
        let macos = paths::append(&app, "Contents/MacOS");
        std::fs::create_dir_all(&macos).expect("folder");
        let info = [
            ("CFBundleIdentifier", BUNDLE_ID),
            ("CFBundleShortVersionString", version),
            ("CFBundleExecutable", "Broom"),
            ("CFBundlePackageType", "APPL"),
        ];
        std::fs::write(paths::append(&app, "Contents/Info.plist"), plist(&info)).expect("write");
        std::fs::copy("/usr/bin/true", paths::append(&macos, "Broom")).expect("copy");
        let sign = [
            "/usr/bin/codesign".to_string(),
            "--force".into(),
            "--sign".into(),
            "-".into(),
            app.clone(),
        ];
        let r = shell::run(&sign);
        assert!(r.ok(), "{}", r.stderr);
        app
    }

    #[test]
    fn refuses_an_archive_holding_a_link_instead_of_an_app() {
        let fx = Fixture::new("refusesAnArchiveHoldingALinkInsteadOfAnApp");
        let real = ad_hoc_app(&fx, "0.5.0");
        let pack = fx.path("pack");
        std::fs::create_dir_all(&pack).expect("folder");
        std::os::unix::fs::symlink(&real, paths::append(&pack, "Broom.app")).expect("link");
        let zip = fx.path("Broom-0.5.0.zip");
        let ditto = [
            "/usr/bin/ditto".to_string(),
            "-c".into(),
            "-k".into(),
            pack,
            zip.clone(),
        ];
        assert!(shell::run(&ditto).ok());
        let installed = fx.path("Applications/Broom.app");
        std::fs::create_dir_all(&installed).expect("folder");
        assert_eq!(
            unpack(&zip, &version("0.5.0"), &installed),
            Err(UpdateError::WrongApp("Broom.app".into()))
        );
        // The link went with the folder it was unpacked into; what it pointed to stayed.
        assert!(paths::exists(&real));
    }

    #[test]
    fn refuses_apps_not_signed_with_the_projects_developer_id() {
        let fx = Fixture::new("refusesAppsNotSignedWithTheProjectsDeveloperID");
        let app = ad_hoc_app(&fx, "0.5.0");
        let check = [
            "/usr/bin/codesign".to_string(),
            "--verify".into(),
            "--strict".into(),
            app.clone(),
        ];
        assert!(shell::run(&check).ok());
        assert!(matches!(
            verify(&app, &version("0.5.0")),
            Err(UpdateError::Signature(_))
        ));
        let req = requirement_for_team("B075MU65E3").expect("valid team id");
        assert!(matches!(
            check_signature(&app, &req),
            Err(UpdateError::Signature(_))
        ));
        assert_eq!(requirement_for_team("bad"), None);
    }

    #[test]
    fn reads_checksums_file() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let sums = format!("{a}  Broom-0.5.0.dmg\n{b}  Broom-0.5.0.zip\n");
        assert_eq!(
            checksum(&sums, "Broom-0.5.0.zip"),
            Some(b.to_lowercase())
        );
        assert_eq!(checksum(&sums, "Broom-0.5.zip"), None);
        assert_eq!(
            checksum("short  Broom-0.5.0.zip", "Broom-0.5.0.zip"),
            None
        );
    }

    #[test]
    fn swap_trades_places_and_drops_the_old_copy() {
        let fx = Fixture::new("swapTradesPlacesAndDropsTheOldCopy");
        let installed = paths::deleting_last(&paths::deleting_last(
            &fx.file("Applications/Broom.app/Contents/old", "old"),
        ));
        let staged = paths::deleting_last(&paths::deleting_last(
            &fx.file("stage/Broom.app/Contents/new", "new"),
        ));
        assert_eq!(blocker(&installed), None);
        swap(&staged, &installed).expect("swap");
        assert!(paths::exists(&paths::append(&installed, "Contents/new")));
        assert!(!paths::exists(&paths::append(&installed, "Contents/old")));
        assert!(!paths::exists(&staged));
        assert!(swap(&staged, &installed).is_err());
    }

    #[test]
    fn knows_where_it_cant_replace_itself() {
        let translocated = "/private/var/folders/xy/T/AppTranslocation/1234/d/Broom.app";
        assert!(blocker(translocated).is_some());
        assert!(blocker("/System/Applications/Calculator.app").is_some());
    }

    #[test]
    fn prunes_old_downloads() {
        let fx = Fixture::new("prunesOldDownloads");
        for n in [
            "Broom-0.4.1.zip",
            "Broom-0.5.0.zip",
            "Broom-0.5.1.zip",
            "partial.tmp",
        ] {
            fx.file(&format!("u/{n}"), "x");
        }
        prune_downloads(&fx.path("u"), &version("0.5.0"));
        assert_eq!(list(&fx.path("u")), ["Broom-0.5.1.zip"]);
    }

    #[test]
    fn relaunch_helper_runs_in_its_own_session() {
        let fx = Fixture::new("relaunchHelperRunsInItsOwnSession");
        let out = fx.path("pgid");
        let script = r#"echo "$$ $(ps -o pgid= -p $$)" > "$1""#;
        let argv = [
            "/bin/sh".to_string(),
            "-c".into(),
            script.to_string(),
            "sh".into(),
            out.clone(),
        ];
        spawn_detached(&argv).expect("spawn");
        let mut text = String::new();
        for _ in 0..100 {
            if !text.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
            text = std::fs::read_to_string(&out)
                .map(|t| t.trim().to_string())
                .unwrap_or_default();
        }
        let ids: Vec<i32> = text.split(' ').filter_map(|s| s.parse().ok()).collect();
        assert_eq!(ids.len(), 2, "{text}");
        assert_eq!(ids[0], ids[1], "the helper leads its own process group");
        assert_ne!(ids[1], unsafe { libc::getpgrp() });
    }

    #[test]
    #[ignore = "hits GitHub"]
    fn latest_finds_the_newest_release() {
        let r = latest("Broom/test").expect("latest");
        assert_eq!(r.archive_name, format!("Broom-{}.zip", r.version));
        assert!(r.page.starts_with("https://github.com/") && r.published.is_some());
    }

    #[test]
    #[ignore = "hits GitHub"]
    fn download_unpacks_and_verifies_the_real_release() {
        let fx = Fixture::new("downloadTheRealRelease");
        let r = latest("Broom/test").expect("latest");
        let archive = download(&r, &fx.path("u"), "Broom/test").expect("download");
        // A good copy already there is reused.
        assert_eq!(
            download(&r, &fx.path("u"), "Broom/test").expect("download"),
            archive
        );
        let installed = fx.path("Applications/Broom.app");
        std::fs::create_dir_all(&installed).expect("folder");
        let app = unpack(&archive, &r.version, &installed).expect("unpacked");
        assert_eq!(paths::last_component(&app), "Broom.app");
        remove_path(&paths::deleting_last(&app));
    }
}
