//! Ports of `LargeFileTests`, `BrowserTests`, `framesMatchOnlyTheirOwnVideo` and
//! `frameSequenceVersusCameraBurst` from the Swift suite.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use disk_core::fastscan::ScanOptions;
use disk_core::fmt::l;
use disk_core::insights::ActivityIndex;
use disk_core::model::{
    Plan, Planner, ReclaimAction, ReclaimItem, RecognizeContext, Thing, ThingKind, Tier,
};
use disk_core::paths;
use disk_core::reclaim::{Executor, Status};
use disk_core::recognizers::app::App;
use disk_core::recognizers::browser::BrowserRecognizer;
use disk_core::recognizers::frames::FrameSequenceRecognizer;
use disk_core::recognizers::large_file::{LargeFileRecognizer, group};
use disk_core::shell;
use disk_core::tree::ScanTree;

static SEQ: AtomicU32 = AtomicU32::new(0);

/// A scratch folder on the data volume (APFS, so clones work). Removed when dropped.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    fn new(name: &str) -> Fixture {
        let id = format!(
            "{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        );
        let base = std::env::temp_dir().join("smd-tests").join(id);
        let root = base.join(name);
        std::fs::create_dir_all(&root).expect("fixture folder");
        Fixture { root }
    }

    fn path(&self, rel: &str) -> String {
        self.root.join(rel).to_string_lossy().into_owned()
    }

    fn file(&self, rel: &str, mb: usize, text: Option<&str>) -> String {
        let p = self.root.join(rel);
        std::fs::create_dir_all(p.parent().expect("parent")).expect("folder");
        match text {
            Some(t) => std::fs::write(&p, t).expect("write"),
            None => {
                let mut bytes = vec![0u8; mb.max(1) << 20];
                // Zeros may live nowhere on APFS: a non-zero byte in every page keeps the size honest.
                let mut x = 0x2545_F491_4F6C_DD1Du64 ^ bytes.len() as u64;
                for b in bytes.iter_mut().step_by(4096) {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    *b = (x % 255 + 1) as u8;
                }
                std::fs::write(&p, bytes).expect("write");
            }
        }
        p.to_string_lossy().into_owned()
    }

    fn scan(&self) -> ScanTree {
        ScanTree::scan(&[self.path("")], None, &ScanOptions::default(), None, None).expect("scan")
    }

    /// Starts a program whose command line names `rel`, like an MCP server npx runs.
    fn running_program_using(&self, rel: &str) -> Child {
        let p = self.file(rel, 0, Some(""));
        Command::new("/usr/bin/tail")
            .args(["-f", &p])
            .stdout(Stdio::null())
            .spawn()
            .expect("tail")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn context<'a>(tree: &'a ScanTree, activity: &'a ActivityIndex) -> RecognizeContext<'a> {
    let mut c = RecognizeContext::new(tree, activity, disk_core::fmt::now(), 30, paths::home_dir());
    c.allow_any_path = true;
    c
}

fn rows(path: &str, table: &str, cond: Option<&str>) -> i64 {
    let Ok(db) =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
    else {
        return -1;
    };
    let sql = format!(
        "SELECT count(*) FROM {table}{}",
        cond.map(|c| format!(" WHERE {c}")).unwrap_or_default()
    );
    db.query_row(&sql, [], |r| r.get::<_, i64>(0)).unwrap_or(-1)
}

/// A small SQLite database made from statements, standing in for a browser's.
fn make_db(path: &str, sql: &str) {
    std::fs::create_dir_all(Path::new(path).parent().expect("parent")).expect("folder");
    let db = rusqlite::Connection::open(path).expect("open database");
    db.execute_batch(sql).unwrap_or_else(|e| panic!("sql: {e}"));
}

fn app(path: &str, id: &str, name: &str, folder_names: &[&str]) -> App {
    App {
        path: path.to_string(),
        id: id.to_string(),
        name: name.to_string(),
        folder_names: folder_names.iter().map(|s| s.to_string()).collect(),
        app_store: false,
        movable: true,
    }
}

// ---- large files

/// Only big files nothing else lists: not in dot folders, folded dependencies, git, or other
/// items; a sharded model as one folder; vault chunks never.
#[test]
fn only_what_nothing_else_lists() {
    let f = Fixture::new("largefiles");
    f.file("Downloads/Foo-1.2.3-arm64.dmg", 3, None);
    f.file("Downloads/notes.txt", 0, Some("small"));
    f.file("Movies/clip.mov", 3, None);
    f.file("Movies/Old.app/Contents/MacOS/old", 3, None);
    f.file(".tool/disk.img", 3, None); // a tool's own data
    f.file("proj/package.json", 0, Some("{}"));
    f.file("proj/node_modules/x/blob.bin", 3, None); // folded
    f.file("proj/data/tracked.bin", 3, None);
    f.file("proj/data/untracked.bin", 3, None);
    assert!(shell::run(&["git".into(), "init".into(), "-q".into(), f.path("proj")]).ok());
    assert!(
        shell::run(&[
            "git".into(),
            "-C".into(),
            f.path("proj"),
            "add".into(),
            "data/tracked.bin".into()
        ])
        .ok()
    );
    f.file("render/frames/0001.bin", 3, None); // another recognizer's item
    f.file("models/sd/model_index.json", 0, Some("{}"));
    f.file("models/sd/unet/a.safetensors", 3, None);
    f.file("models/sd/vae/b.safetensors", 3, None);
    f.file("models/lone.gguf", 3, None);
    f.file("vault/d/AB/x.c9r", 3, None); // a Cryptomator chunk

    let foo = app("/Applications/Foo.app", "com.example.foo", "Foo", &["Foo"]);
    let activity = ActivityIndex::new();
    let things = LargeFileRecognizer::recognize_from(
        &context(&f.scan(), &activity),
        &[f.path("render/frames")],
        Some(&[foo]),
        2_000_000,
        2_000_000,
    );
    let by_id: HashMap<String, &Thing> = things.iter().map(|t| (t.id.clone(), t)).collect();
    let listed: HashSet<String> = things
        .iter()
        .flat_map(|t| t.items.iter())
        .filter_map(|i| i.path.clone())
        .collect();
    let expected: HashSet<String> = [
        f.path("Downloads/Foo-1.2.3-arm64.dmg"),
        f.path("Movies/clip.mov"),
        f.path("Movies/Old.app"),
        f.path("proj/data/untracked.bin"),
        f.path("models/sd"),
        f.path("models/lone.gguf"),
    ]
    .into_iter()
    .collect();
    assert_eq!(listed, expected);
    assert!(by_id["large:installer"].items[0].reason.contains("Foo")); // already installed
    assert_eq!(by_id["large:model"].items.len(), 2);
    assert_eq!(by_id["large:app"].items.len(), 1);
    // Your files: to the Trash, never preselected.
    for t in &things {
        assert_eq!(t.kind, ThingKind::LargeFile);
        for i in &t.items {
            assert!(
                !i.preselected && i.tier == Tier::Yours && i.action.is_trash_only(),
                "{i:?}"
            );
        }
    }
}

#[test]
fn installers_name_their_app() {
    let apps = [
        app(
            "/Applications/Google Chrome.app",
            "com.google.Chrome",
            "Google Chrome",
            &["Google Chrome", "Chrome"],
        ),
        app("/Applications/Cursor.app", "x", "Cursor", &["Cursor"]),
        app("/Applications/OrbStack.app", "y", "OrbStack", &["OrbStack"]),
    ];
    // `installedNames` and `installedApp` are private in Swift too; the reasons carry the answer.
    let f = Fixture::new("installers");
    for name in [
        "googlechrome.dmg",
        "Google Chrome.dmg",
        "Cursor-darwin-universal.dmg",
        "OrbStack_v1.9.2_19123_arm64.dmg",
        "Cursors-Pack.dmg",
        "Archive.dmg",
    ] {
        f.file(&format!("Downloads/{name}"), 1, None);
    }
    let activity = ActivityIndex::new();
    let things = LargeFileRecognizer::recognize_from(
        &context(&f.scan(), &activity),
        &[],
        Some(&apps),
        1_000_000,
        1_000_000,
    );
    let says = |name: &str| -> Option<String> {
        let item = things
            .iter()
            .flat_map(|t| t.items.iter())
            .find(|i| i.label.ends_with(name))
            .expect("listed");
        let reason = &item.reason;
        ["Google Chrome", "Cursor", "OrbStack"]
            .iter()
            .find(|a| {
                reason.contains(&format!("{} is already installed", a))
                    || reason.contains(&format!("已经装了 {}", a))
            })
            .map(|s| s.to_string())
    };
    assert_eq!(says("googlechrome.dmg").as_deref(), Some("Google Chrome"));
    assert_eq!(says("Google Chrome.dmg").as_deref(), Some("Google Chrome"));
    assert_eq!(
        says("Cursor-darwin-universal.dmg").as_deref(),
        Some("Cursor")
    );
    assert_eq!(
        says("OrbStack_v1.9.2_19123_arm64.dmg").as_deref(),
        Some("OrbStack")
    );
    assert_eq!(says("Cursors-Pack.dmg"), None);
    assert_eq!(says("Archive.dmg"), None);
    assert_eq!(group("x.c9r", false), None);
    assert_eq!(
        group("x.vmwarevm", true),
        Some(disk_core::recognizers::large_file::Group::Vm)
    );
}

// ---- browsers

/// A Chromium profile: what its History, Cookies and Web Data hold, as Chrome lays them out.
fn chrome_profile(f: &Fixture, rel: &str, urls: usize) {
    let p = f.path(rel);
    let inserts: Vec<String> = (0..urls).map(|i| format!("INSERT INTO urls(url) VALUES('https://example.com/{i}'); INSERT INTO visits(url) VALUES({});", i + 1)).collect();
    make_db(&format!("{p}/History"), &format!(
        "CREATE TABLE meta(key TEXT, value TEXT); INSERT INTO meta VALUES('version', '70');
            CREATE TABLE urls(id INTEGER PRIMARY KEY, url TEXT);
            CREATE TABLE visits(id INTEGER PRIMARY KEY, url INTEGER);
            CREATE TABLE keyword_search_terms(term TEXT); INSERT INTO keyword_search_terms VALUES('secret');
            CREATE TABLE downloads(id INTEGER PRIMARY KEY, target TEXT); INSERT INTO downloads(target) VALUES('/x.dmg');
            CREATE TABLE downloads_url_chains(id INTEGER, url TEXT); INSERT INTO downloads_url_chains VALUES(1, 'https://x');
            CREATE TABLE history_sync_metadata(id INTEGER); INSERT INTO history_sync_metadata VALUES(1);
            {}",
        inserts.join("\n")
    ));
    make_db(
        &format!("{p}/Cookies"),
        "CREATE TABLE meta(key TEXT, value TEXT); CREATE TABLE cookies(host TEXT);
            INSERT INTO cookies VALUES('a'); INSERT INTO cookies VALUES('b'); INSERT INTO cookies VALUES('c');",
    );
    make_db(
        &format!("{p}/Web Data"),
        "CREATE TABLE autocomplete(name TEXT, value TEXT); INSERT INTO autocomplete VALUES('email', 'me@example.com');
            CREATE TABLE credit_cards(n TEXT); INSERT INTO credit_cards VALUES('card');
            CREATE TABLE keywords(k TEXT); INSERT INTO keywords VALUES('my search engine');",
    );
    make_db(
        &format!("{p}/Top Sites"),
        "CREATE TABLE meta(key TEXT); INSERT INTO meta VALUES('v'); CREATE TABLE top_sites(url TEXT); INSERT INTO top_sites VALUES('x');",
    );
    f.file(&format!("{rel}/Visited Links"), 0, Some("hashes"));
    f.file(&format!("{rel}/Sessions/Session_1"), 0, Some("tabs"));
    f.file(&format!("{rel}/Bookmarks"), 0, Some("{}"));
    f.file(&format!("{rel}/Login Data"), 0, Some("passwords"));
    f.file(&format!("{rel}/GPUCache/data_0"), 2, None);
}

#[test]
fn chromium_profiles_erased_as_asked() {
    let f = Fixture::new("chromium");
    f.file(
        "support/Google/Chrome/Local State",
        0,
        Some(r#"{"profile":{"info_cache":{"Default":{"name":"Me"},"Profile 1":{"name":"Work"}}}}"#),
    );
    chrome_profile(&f, "support/Google/Chrome/Default", 2);
    chrome_profile(&f, "support/Google/Chrome/Profile 1", 1);
    f.file("caches/Google/Chrome/Default/Cache/data_1", 2, None);
    f.file("support/Google/Chrome/GrShaderCache/s", 1, None);
    let activity = ActivityIndex::new();
    let tree = f.scan();
    let things = BrowserRecognizer::recognize_in(
        &context(&tree, &activity),
        Some(&[]),
        &[],
        &f.path("support"),
        &f.path("caches"),
        &f.path("none"),
    );
    let titles: Vec<&str> = things.iter().map(|t| t.title.as_str()).collect();
    assert_eq!(titles, ["Google Chrome · Me", "Google Chrome · Work"]);
    let me = &things[0];
    assert_eq!(me.kind, ThingKind::Browser);
    assert!(me.detail.is_some()); // no Chrome installed here: left behind
    let item = |key: &str| {
        me.items
            .iter()
            .find(|i| i.id.split(':').nth(1) == Some(key))
            .expect(key)
    };
    let keys: HashSet<&str> = me
        .items
        .iter()
        .filter_map(|i| i.id.split(':').nth(1))
        .collect();
    assert_eq!(
        keys,
        HashSet::from([
            "history",
            "downloads",
            "cookies",
            "forms",
            "sessions",
            "cache"
        ])
    );
    assert_eq!(item("history").records, Some(2));
    assert_eq!(item("cookies").records, Some(3));
    assert_eq!(item("forms").records, Some(1));
    assert!(me.items.iter().all(|i| !i.preselected));
    assert_eq!(item("cache").tier, Tier::Regenerable);
    assert_eq!(item("cookies").tier, Tier::Erase);
    let cache: HashSet<String> = ReclaimAction::paths(&item("cache").action)
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(
        cache,
        HashSet::from([
            f.path("support/Google/Chrome/Default/GPUCache"),
            f.path("caches/Google/Chrome/Default"),
            f.path("support/Google/Chrome/GrShaderCache")
        ])
    );
    // Nothing is ever erased by default, even if an item claimed to be preselected.
    let mut pre = me.clone();
    for i in pre.items.iter_mut() {
        i.preselected = true;
    }
    let Plan { items, .. } = Planner::plan(&[pre], None);
    assert!(items.iter().all(|i| i.tier != Tier::Erase));

    // History: visits, addresses and searches go; downloads, sync bookkeeping and the schema stay.
    let p = f.path("support/Google/Chrome/Default");
    let mut ex = Executor::new(None, |_: &str| {});
    let h = &ex.run(std::slice::from_ref(item("history")))[0];
    assert_eq!(h.status, Status::Done, "{}", h.message);
    assert_eq!(rows(&format!("{p}/History"), "urls", None), 0);
    assert_eq!(rows(&format!("{p}/History"), "visits", None), 0);
    assert_eq!(
        rows(&format!("{p}/History"), "keyword_search_terms", None),
        0
    );
    assert_eq!(rows(&format!("{p}/History"), "downloads", None), 1);
    assert_eq!(
        rows(&format!("{p}/History"), "history_sync_metadata", None),
        1
    );
    assert_eq!(rows(&format!("{p}/History"), "meta", None), 1);
    assert_eq!(rows(&format!("{p}/Top Sites"), "top_sites", None), 0);
    assert_eq!(rows(&format!("{p}/Top Sites"), "meta", None), 1);
    assert!(!paths::exists(&format!("{p}/Visited Links")));
    // Form entries go; cards and search engines stay. Bookmarks and passwords are never touched.
    assert_eq!(
        ex.run(std::slice::from_ref(item("forms")))[0].status,
        Status::Done
    );
    assert_eq!(rows(&format!("{p}/Web Data"), "autocomplete", None), 0);
    assert_eq!(rows(&format!("{p}/Web Data"), "credit_cards", None), 1);
    assert_eq!(rows(&format!("{p}/Web Data"), "keywords", None), 1);
    assert_eq!(
        ex.run(std::slice::from_ref(item("downloads")))[0].status,
        Status::Done
    );
    assert_eq!(rows(&format!("{p}/History"), "downloads", None), 0);
    assert_eq!(
        rows(&format!("{p}/History"), "downloads_url_chains", None),
        0
    );
    assert!(paths::exists(&format!("{p}/Bookmarks")) && paths::exists(&format!("{p}/Login Data")));
    // The other profile is untouched.
    assert_eq!(
        rows(
            &f.path("support/Google/Chrome/Profile 1/History"),
            "urls",
            None
        ),
        1
    );
}

/// A browser that still has its database open: nothing is erased, and the reason says why.
#[test]
fn locked_database_is_left_alone() {
    let f = Fixture::new("locked");
    chrome_profile(&f, "support/Chromium/Default", 1);
    let activity = ActivityIndex::new();
    let tree = f.scan();
    let things = BrowserRecognizer::recognize_in(
        &context(&tree, &activity),
        Some(&[]),
        &[],
        &f.path("support"),
        &f.path("caches"),
        &f.path("none"),
    );
    let cookies = things[0]
        .items
        .iter()
        .find(|i| i.id.starts_with("browser:cookies:"))
        .expect("cookies");
    let db = rusqlite::Connection::open(f.path("support/Chromium/Default/Cookies")).expect("open");
    db.execute_batch(
        "PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; SELECT count(*) FROM cookies;",
    )
    .expect("lock");
    let o = Executor::new(None, |_: &str| {})
        .run(std::slice::from_ref(cookies))
        .remove(0);
    db.execute_batch("ROLLBACK").expect("unlock");
    assert_eq!(o.status, Status::Failed);
    assert!(o.message.contains(&l("占用", "in use")), "{}", o.message);
    drop(db);
    assert_eq!(
        rows(&f.path("support/Chromium/Default/Cookies"), "cookies", None),
        3
    );
}

/// While the browser runs, none of its items run, whatever they are.
#[test]
fn running_browser_is_left_alone() {
    let f = Fixture::new("runningbrowser");
    chrome_profile(&f, "support/Google/Chrome/Default", 1);
    let bundle = f.path("Apps/Google Chrome.app");
    f.file(
        "Apps/Google Chrome.app/Contents/MacOS/Google Chrome",
        1,
        None,
    );
    let chrome = app(
        &bundle,
        "com.google.Chrome",
        "Google Chrome",
        &["Google Chrome"],
    );
    let activity = ActivityIndex::new();
    let tree = f.scan();
    let things = BrowserRecognizer::recognize_in(
        &context(&tree, &activity),
        Some(&[chrome]),
        &[],
        &f.path("support"),
        &f.path("caches"),
        &f.path("none"),
    );
    let t = &things[0];
    assert!(t.detail.is_none());
    assert!(
        t.items
            .iter()
            .all(|i| i.app.as_deref() == Some(bundle.as_str()))
    );
    let history = t
        .items
        .iter()
        .find(|i| i.id.starts_with("browser:history:"))
        .expect("history");
    let mut running = f.running_program_using("Apps/Google Chrome.app/Contents/Frameworks/helper");
    let o = Executor::new(None, |_: &str| {})
        .run(std::slice::from_ref(history))
        .remove(0);
    let _ = running.kill();
    let _ = running.wait();
    assert_eq!(o.status, Status::Skipped);
    assert!(o.message.contains("Google Chrome"), "{}", o.message);
    assert_eq!(
        rows(
            &f.path("support/Google/Chrome/Default/History"),
            "urls",
            None
        ),
        1
    );
}

/// Firefox: visits go, pages go unless bookmarked, bookmarks stay.
#[test]
fn firefox_history_keeps_bookmarks() {
    let f = Fixture::new("firefox");
    f.file(
        "support/Firefox/profiles.ini",
        0,
        Some(
            "[Install4F96D1932A9F858E]
Default=Profiles/abc.default-release

[Profile0]
Name=default-release
IsRelative=1
Path=Profiles/abc.default-release
",
        ),
    );
    let p = f.path("support/Firefox/Profiles/abc.default-release");
    make_db(
        &format!("{p}/places.sqlite"),
        "CREATE TABLE moz_origins(id INTEGER PRIMARY KEY, host TEXT);
            INSERT INTO moz_origins VALUES(1, 'kept.org'); INSERT INTO moz_origins VALUES(2, 'gone.org');
            CREATE TABLE moz_places(id INTEGER PRIMARY KEY, url TEXT, visit_count INTEGER, last_visit_date INTEGER,
                                    foreign_count INTEGER, origin_id INTEGER);
            INSERT INTO moz_places VALUES(1, 'https://kept.org', 3, 100, 1, 1);
            INSERT INTO moz_places VALUES(2, 'https://gone.org', 2, 200, 0, 2);
            CREATE TABLE moz_historyvisits(id INTEGER PRIMARY KEY, place_id INTEGER);
            INSERT INTO moz_historyvisits(place_id) VALUES(1); INSERT INTO moz_historyvisits(place_id) VALUES(2);
            CREATE TABLE moz_bookmarks(id INTEGER PRIMARY KEY, fk INTEGER); INSERT INTO moz_bookmarks(fk) VALUES(1);
            CREATE TABLE moz_annos(id INTEGER PRIMARY KEY, place_id INTEGER); INSERT INTO moz_annos(place_id) VALUES(2);
            CREATE TABLE moz_inputhistory(place_id INTEGER, input TEXT); INSERT INTO moz_inputhistory VALUES(2, 'go');",
    );
    make_db(
        &format!("{p}/cookies.sqlite"),
        "CREATE TABLE moz_cookies(host TEXT); INSERT INTO moz_cookies VALUES('a');",
    );
    make_db(
        &format!("{p}/formhistory.sqlite"),
        "CREATE TABLE moz_formhistory(v TEXT); INSERT INTO moz_formhistory VALUES('a');",
    );
    f.file(
        "caches/Firefox/Profiles/abc.default-release/cache2/entries/x",
        2,
        None,
    );
    let activity = ActivityIndex::new();
    let tree = f.scan();
    let things = BrowserRecognizer::recognize_in(
        &context(&tree, &activity),
        Some(&[]),
        &[],
        &f.path("support"),
        &f.path("caches"),
        &f.path("none"),
    );
    let t = &things[0];
    assert_eq!(t.title, "Firefox");
    let history = t
        .items
        .iter()
        .find(|i| i.id.starts_with("browser:history:"))
        .expect("history");
    assert_eq!(history.records, Some(2));
    assert!(
        t.items
            .iter()
            .any(|i| i.id.starts_with("browser:cache:") && i.tier == Tier::Regenerable)
    );
    let o = Executor::new(None, |_: &str| {})
        .run(std::slice::from_ref(history))
        .remove(0);
    assert_eq!(o.status, Status::Done, "{}", o.message);
    let places = format!("{p}/places.sqlite");
    assert_eq!(rows(&places, "moz_historyvisits", None), 0);
    assert_eq!(rows(&places, "moz_inputhistory", None), 0);
    assert_eq!(rows(&places, "moz_annos", None), 0);
    assert_eq!(rows(&places, "moz_places", None), 1);
    assert_eq!(
        rows(&places, "moz_places", Some("id = 1 AND visit_count = 0")),
        1
    );
    assert_eq!(rows(&places, "moz_bookmarks", None), 1);
    assert_eq!(rows(&places, "moz_origins", None), 1);
}

/// Erase is its own tier: reports keep its raw values, and it sorts before guide-only items.
#[test]
fn erase_tier() {
    assert!(Tier::Erase < Tier::Guide && Tier::Yours < Tier::Erase);
    let mut i = ReclaimItem::new(
        "e",
        "e",
        None,
        0,
        None,
        Tier::Erase,
        ReclaimAction::Erase {
            db: "/x".into(),
            sql: vec!["DELETE FROM t".into()],
        },
        None,
        "",
        false,
    );
    i.records = Some(5);
    let back: ReclaimItem = serde_json::to_string(&i)
        .and_then(|s| serde_json::from_str(&s))
        .expect("round trip");
    assert_eq!(back.tier, Tier::Erase);
    assert_eq!(back.records, Some(5));
    assert_eq!(back.action, i.action);
    assert!(i.action.paths().is_empty());
    assert_eq!(i.action.databases(), ["/x"]);
    // Older items without a record count still load.
    let mut old = serde_json::to_value(&i).expect("json");
    old.as_object_mut().expect("object").remove("records");
    let old: ReclaimItem = serde_json::from_value(old).expect("decode");
    assert_eq!(old.records, None);
}

// ---- render frames

/// `count` numbered PNG frames of noise, 320×180, so 300 of them pass the 50 MB bar.
fn frames(f: &Fixture, dir: &str, count: usize) {
    let mut png = Vec::new();
    noise_rgb(320, 180)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("png");
    assert!(png.len() > 170_000, "{}", png.len());
    std::fs::create_dir_all(f.path(dir)).expect("folder");
    for i in 0..count {
        std::fs::write(f.path(&format!("{dir}/{i:05}.png")), &png).expect("frame");
    }
}

/// Random-coloured pixels: noise doesn't compress, so each frame is about the size of its bytes.
fn noise_rgb(w: u32, h: u32) -> image::RgbImage {
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    let pixels: Vec<u8> = (0..w as usize * h as usize * 3)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect();
    image::ImageBuffer::from_raw(w, h, pixels).expect("buffer")
}

/// A JPEG that carries a camera maker in its EXIF, like a photo does.
fn camera_jpeg(f: &Fixture, rel: &str) {
    let mut jpg = Vec::new();
    image::DynamicImage::ImageRgb8(noise_rgb(64, 36))
        .write_to(
            &mut std::io::Cursor::new(&mut jpg),
            image::ImageFormat::Jpeg,
        )
        .expect("jpeg");
    // APP1: "Exif\0\0" + a little-endian TIFF with one IFD whose only entry is Make.
    let mut tiff: Vec<u8> = Vec::new();
    tiff.extend_from_slice(b"II*\0\x08\0\0\0");
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x010Fu16.to_le_bytes());
    tiff.extend_from_slice(&2u16.to_le_bytes());
    tiff.extend_from_slice(&6u32.to_le_bytes());
    tiff.extend_from_slice(&26u32.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    while tiff.len() < 26 {
        tiff.push(0);
    }
    tiff.extend_from_slice(b"Apple\0");
    let mut app1 = Vec::new();
    app1.extend_from_slice(b"Exif\0\0");
    app1.extend_from_slice(&tiff);
    let mut out = Vec::new();
    out.extend_from_slice(&jpg[..2]);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpg[2..]);
    let p = f.path(rel);
    std::fs::create_dir_all(Path::new(&p).parent().expect("parent")).expect("folder");
    std::fs::write(p, &out).expect("jpeg");
}

fn box_(ty: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 8);
    out.extend_from_slice(&((payload.len() + 8) as u32).to_be_bytes());
    out.extend_from_slice(ty);
    out.extend_from_slice(payload);
    out
}

/// An MP4 with one video track of exactly `n` samples (the sample table is all a reader needs).
fn mp4(n: u32) -> Vec<u8> {
    let z = |n: usize| vec![0u8; n];
    let u32s = |v: &[u32]| v.iter().flat_map(|x| x.to_be_bytes()).collect::<Vec<u8>>();
    let mvhd = box_(
        b"mvhd",
        &[
            u32s(&[0, 0, 0, 1000, n]),
            0x00010000u32.to_be_bytes().to_vec(),
            vec![1, 0],
            z(10),
            z(36),
            z(24),
            u32s(&[2]),
        ]
        .concat(),
    );
    let tkhd = box_(
        b"tkhd",
        &[
            u32s(&[0, 0, 0, 1]),
            z(4),
            u32s(&[n]),
            z(8),
            z(6),
            z(36),
            u32s(&[0, 0]),
        ]
        .concat(),
    );
    let mdhd = box_(
        b"mdhd",
        &[u32s(&[0, 0, 0, 24, n]), vec![0x15, 0xC7], z(2)].concat(),
    );
    let hdlr = box_(
        b"hdlr",
        &[u32s(&[0, 0]), b"vide".to_vec(), z(12), vec![0]].concat(),
    );
    let stsd = box_(b"stsd", &[u32s(&[0, 1]), box_(b"avc1", &z(78))].concat());
    let stts = box_(b"stts", &[u32s(&[0, 1, n, 1])].concat());
    let stsz = box_(b"stsz", &[u32s(&[0, 0, n])].concat());
    let stbl = box_(b"stbl", &[stsd, stts, stsz].concat());
    let minf = box_(b"minf", &stbl);
    let mdia = box_(b"mdia", &[mdhd, hdlr, minf].concat());
    let trak = box_(b"trak", &[tkhd, mdia].concat());
    let moov = box_(b"moov", &[mvhd, trak].concat());
    [
        box_(b"ftyp", b"isom\0\0\x02\0isom"),
        moov,
        box_(b"mdat", &[0u8; 16]),
    ]
    .concat()
}

fn video(f: &Fixture, rel: &str, n: u32) {
    let p = f.path(rel);
    std::fs::create_dir_all(Path::new(&p).parent().expect("parent")).expect("folder");
    std::fs::write(p, mp4(n)).expect("mp4");
}

#[test]
fn frames_match_only_their_own_video() {
    let f = Fixture::new("frames");
    frames(&f, "show/ep1/frames", 320);
    frames(&f, "show/ep2/frames", 321); // its own video is gone; ep1's is one frame off
    frames(&f, "pix/frames", 330);
    frames(&f, "solo/render", 310);
    video(&f, "show/ep1/ep1.mp4", 320);
    video(&f, "solo/render/final.mp4", 310); // saved among its own frames
    video(&f, "pix/out/near.mp4", 340); // 2.9% off
    f.file("wbd/repo/.git/HEAD", 0, Some("ref"));
    video(&f, "wbd/repo/build/body.mp4", 330); // same count, but another project's
    let activity = ActivityIndex::new();
    let things = FrameSequenceRecognizer::recognize(&context(&f.scan(), &activity));
    let all: Vec<&ReclaimItem> = things.iter().flat_map(|t| t.items.iter()).collect();
    let tier = |rel: &str| {
        all.iter()
            .find(|i| i.path.as_deref() == Some(f.path(rel).as_str()))
            .map(|i| i.tier)
    };
    assert_eq!(tier("show/ep1/frames"), Some(Tier::Regenerable));
    assert!(
        all.iter()
            .find(|i| i.path.as_deref() == Some(f.path("show/ep1/frames").as_str()))
            .expect("ep1")
            .reason
            .contains("ep1.mp4")
    );
    assert_eq!(tier("solo/render"), Some(Tier::Regenerable));
    assert_eq!(tier("show/ep2/frames"), Some(Tier::Yours));
    assert_eq!(tier("pix/frames"), Some(Tier::Yours));
}

#[test]
fn frame_sequence_versus_camera_burst() {
    let f = Fixture::new("camera");
    frames(&f, "render/frames", 320);
    assert_eq!(
        FrameSequenceRecognizer::inspect(&f.path("render/frames")).map(|s| s.count),
        Some(320)
    );
    for i in 0..320 {
        camera_jpeg(&f, &format!("photos/IMG_{i:04}.jpg"));
    }
    assert_eq!(FrameSequenceRecognizer::inspect(&f.path("photos")), None);
    for i in 0..320 {
        frames_one(&f, &format!("comfy/ComfyUI_{i:05}_.png"));
    }
    assert_eq!(FrameSequenceRecognizer::inspect(&f.path("comfy")), None);
}

fn frames_one(f: &Fixture, rel: &str) {
    let mut png = Vec::new();
    noise_rgb(320, 180)
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .expect("png");
    let p = f.path(rel);
    std::fs::create_dir_all(Path::new(&p).parent().expect("parent")).expect("folder");
    let mut fh = std::fs::File::create(p).expect("create");
    fh.write_all(&png).expect("frame");
}
