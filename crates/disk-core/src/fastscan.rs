//! The scanner and the tree it builds. A parallel `getattrlistbulk` walker stores a disk as
//! one flat array of nodes: node 0 is a synthetic root whose children are the scan roots, and
//! children always have larger indices than their parents.
//!
//! Every mutable field is an atomic, because worker threads fold collapsed subtrees into one
//! node, and the live index changes the tree under readers in the app.

use std::borrow::Cow;
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use crate::sys;

pub const NONE: u32 = u32::MAX;
const CHUNK_BITS: u32 = 12;
const CHUNK_SIZE: usize = 1 << CHUNK_BITS;
const MAX_CHUNKS: usize = 1 << 13; // 33.5M nodes max; 750 KB per chunk instead of 12 MB.

pub const F_DIR: u32 = 0x0000_0001;
pub const F_FILE: u32 = 0x0000_0002;
/// The whole subtree is folded into this node.
pub const F_COLLAPSED: u32 = 0x0000_0004;
/// `.app`, `.framework`, …: shown as a leaf.
pub const F_PACKAGE: u32 = 0x0000_0008;
/// Could not be read (permissions, or on the privacy skip list).
pub const F_DENIED: u32 = 0x0000_0010;
/// An iCloud placeholder, not descended.
pub const F_DATALESS: u32 = 0x0000_0020;
pub const F_SPARSE: u32 = 0x0000_0040;
/// Another volume, not descended.
pub const F_MOUNTPOINT: u32 = 0x0000_0080;
pub const F_PURGEABLE: u32 = 0x0000_0100;
/// The file's data is a clone or a hard link.
pub const F_SHARED: u32 = 0x0000_0200;
pub const F_SYMLINK: u32 = 0x0000_0400;
/// Removed by a live update; no longer reachable.
pub const F_DETACHED: u32 = 0x0000_0800;
/// A live update was put off; refresh when due.
pub const F_STALE: u32 = 0x0000_1000;

// Marker bits: well-known names found directly inside a directory.
pub const M_GIT: u32 = 0x0000_0001;
pub const M_PACKAGE_JSON: u32 = 0x0000_0002;
pub const M_PYPROJECT: u32 = 0x0000_0004;
pub const M_CARGO_TOML: u32 = 0x0000_0008;
pub const M_GO_MOD: u32 = 0x0000_0010;
pub const M_PACKAGE_SWIFT: u32 = 0x0000_0020;
pub const M_XCODEPROJ: u32 = 0x0000_0040;
pub const M_CACHEDIR_TAG: u32 = 0x0000_0080;
pub const M_PYVENV_CFG: u32 = 0x0000_0100;
pub const M_LOCK_PNPM: u32 = 0x0000_0200;
pub const M_LOCK_NPM: u32 = 0x0000_0400;
pub const M_LOCK_YARN: u32 = 0x0000_0800;
pub const M_LOCK_BUN: u32 = 0x0000_1000;
pub const M_LOCK_UV: u32 = 0x0000_2000;
pub const M_LOCK_POETRY: u32 = 0x0000_4000;
pub const M_LOCK_CARGO: u32 = 0x0000_8000;
pub const M_REQUIREMENTS: u32 = 0x0001_0000;
pub const M_POM_XML: u32 = 0x0002_0000;
pub const M_GRADLE: u32 = 0x0004_0000;
pub const M_GITIGNORE: u32 = 0x0008_0000;
pub const M_SETUP_PY: u32 = 0x0010_0000;
pub const M_GEMFILE: u32 = 0x0020_0000;
pub const M_PUBSPEC: u32 = 0x0040_0000;
pub const M_CMAKE: u32 = 0x0080_0000;
pub const M_BLEND: u32 = 0x0100_0000;
/// At least one video file directly inside.
pub const M_VIDEO_FILE: u32 = 0x0200_0000;

const HL_TAG: u64 = 1 << 63;
const BIG_FILE: u64 = 1 << 20;

macro_rules! fields {
    ($($f:ident : $t:ty),* $(,)?) => { paste::paste! {
        $(
            /// The field's current value.
            #[inline]
            pub fn $f(&self) -> <$t as Atom>::Val { Atom::load(&self.$f) }
            #[inline]
            pub fn [<set_ $f>](&self, v: <$t as Atom>::Val) { Atom::store(&self.$f, v) }
            #[inline]
            pub fn [<add_ $f>](&self, v: <$t as Atom>::Val) -> <$t as Atom>::Val { Atom::add(&self.$f, v) }
            #[inline]
            pub fn [<or_ $f>](&self, v: <$t as Atom>::Val) -> <$t as Atom>::Val { Atom::or(&self.$f, v) }
            #[inline]
            pub fn [<max_ $f>](&self, v: <$t as Atom>::Val) { Atom::max(&self.$f, v) }
        )*
    }};
}

pub trait Atom: Default {
    type Val: Copy;
    fn load(&self) -> Self::Val;
    fn store(&self, v: Self::Val);
    fn add(&self, v: Self::Val) -> Self::Val;
    fn or(&self, v: Self::Val) -> Self::Val;
    fn max(&self, v: Self::Val);
}

macro_rules! atom {
    ($t:ty, $v:ty) => {
        impl Atom for $t {
            type Val = $v;
            fn load(&self) -> $v {
                <$t>::load(self, Ordering::Relaxed)
            }
            fn store(&self, v: $v) {
                <$t>::store(self, v, Ordering::Relaxed)
            }
            fn add(&self, v: $v) -> $v {
                <$t>::fetch_add(self, v, Ordering::Relaxed)
            }
            fn or(&self, v: $v) -> $v {
                <$t>::fetch_or(self, v, Ordering::Relaxed)
            }
            fn max(&self, v: $v) {
                self.fetch_max(v, Ordering::Relaxed);
            }
        }
    };
}
atom!(AtomicU32, u32);
atom!(AtomicU64, u64);
atom!(AtomicI64, i64);

/// One directory or big file. Own values plus subtree totals (`t_…`).
#[derive(Default)]
pub struct Node {
    /// The node's name; a scan root is named by its absolute path.
    name: OnceLock<Box<str>>,
    /// The parent's index, or `NONE` for the root.
    parent: AtomicU32,
    ino: AtomicU64,
    /// Flags (`F_…`) and the marker bits (`M_…`) set on this node.
    flags: AtomicU32,
    markers: AtomicU32,
    /// Allocated bytes not shared with other files.
    alloc: AtomicU64,
    /// This node's even share of clone / hard-link data.
    shared: AtomicU64,
    logical: AtomicU64,
    /// File: mtime. Directory: newest mtime of its own entries.
    mtime: AtomicI64,
    nfiles: AtomicU32,
    img_count: AtomicU32,
    img_bytes: AtomicU64,
    vid_bytes: AtomicU64,
    aud_bytes: AtomicU64,
    model_bytes: AtomicU64,
    t_alloc: AtomicU64,
    t_shared: AtomicU64,
    t_logical: AtomicU64,
    t_newest: AtomicI64,
    t_files: AtomicU64,
    first_child: AtomicU32,
    next_sibling: AtomicU32,
}

/// One clone / hard-link member, collected only with `collect_shared`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SharedRec {
    /// The clone id, or the inode with bit 63 set for plain hard links.
    pub key: u64,
    pub ino: u64,
    pub alloc: u64,
    /// Distinct inodes (clones) or names (hard links).
    pub refs: u32,
    /// The node the bytes are attributed to.
    pub node: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct TreeStats {
    pub node_count: u32,
    /// Bytes of clone / hard-link groups, counted once.
    pub shared_unique: u64,
    pub denied_dirs: u64,
    pub files: u64,
    pub dirs: u64,
    pub scan_seconds: f64,
    /// Unix time the tree last matched the disk.
    pub created_at: f64,
    pub threads: u32,
    /// The FSEvents id the tree is current up to (0: unknown).
    pub event_id: u64,
    /// The FSEvents database that `event_id` belongs to.
    pub events_uuid: [u8; 16],
    /// Unreachable nodes left behind by live updates.
    pub detached: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ScanProgress {
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub denied: u64,
}

#[derive(Clone, Debug)]
pub struct ScanOptions {
    /// 0: auto.
    pub threads: usize,
    pub big_file_threshold: u64,
    pub want_private: bool,
    pub collect_shared: bool,
    /// Never fold subtrees (for targeted scans).
    pub no_collapse: bool,
    /// Worker threads run at utility QoS (live updates).
    pub background: bool,
    /// If set, roots on another device become mount-point nodes.
    pub root_device: u32,
    /// Folders never opened (recorded as unreadable): see `Privacy`.
    pub skip: Vec<String>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        Self {
            threads: 0,
            big_file_threshold: BIG_FILE,
            want_private: false,
            collect_shared: false,
            no_collapse: false,
            background: false,
            root_device: 0,
            skip: Vec::new(),
        }
    }
}

/// The whole-disk (or targeted) size tree.
pub struct Tree {
    chunks: Box<[OnceLock<Box<[Node]>>]>,
    count: AtomicU32,
    chunk_lock: Mutex<()>,
    pub shared: Vec<SharedRec>,
    stats: Mutex<TreeStats>,
}

impl Default for Tree {
    fn default() -> Self {
        Self::new()
    }
}

impl Node {
    pub fn set_name(&self, n: Box<str>) {
        let _ = self.name.set(n);
    }

    /// The node's name, as a slice into the tree.
    #[inline]
    pub fn name(&self) -> &str {
        self.name.get().map_or("", |n| n)
    }

    fields! {
        parent: AtomicU32, ino: AtomicU64,
        flags: AtomicU32, markers: AtomicU32, alloc: AtomicU64, shared: AtomicU64, logical: AtomicU64,
        mtime: AtomicI64, nfiles: AtomicU32, img_count: AtomicU32, img_bytes: AtomicU64, vid_bytes: AtomicU64,
        aud_bytes: AtomicU64, model_bytes: AtomicU64, t_alloc: AtomicU64, t_shared: AtomicU64,
        t_logical: AtomicU64, t_newest: AtomicI64, t_files: AtomicU64, first_child: AtomicU32, next_sibling: AtomicU32,
    }

    fn reset(&self) {
        self.set_flags(0);
        self.set_markers(0);
        self.set_alloc(0);
        self.set_shared(0);
        self.set_logical(0);
        self.set_mtime(0);
        self.set_nfiles(0);
        self.set_img_count(0);
        self.set_img_bytes(0);
        self.set_vid_bytes(0);
        self.set_aud_bytes(0);
        self.set_model_bytes(0);
        self.set_t_alloc(0);
        self.set_t_shared(0);
        self.set_t_logical(0);
        self.set_t_newest(0);
        self.set_t_files(0);
        self.set_first_child(NONE);
        self.set_next_sibling(NONE);
    }
}

impl Tree {
    pub fn new() -> Self {
        let chunks = (0..MAX_CHUNKS)
            .map(|_| OnceLock::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Tree {
            chunks,
            count: AtomicU32::new(0),
            chunk_lock: Mutex::new(()),
            shared: Vec::new(),
            stats: Mutex::new(TreeStats::default()),
        }
    }

    pub fn count(&self) -> u32 {
        self.count.load(Ordering::Relaxed)
    }

    #[inline]
    pub fn node(&self, i: u32) -> &Node {
        let chunk = self.chunks[(i >> CHUNK_BITS) as usize]
            .get()
            .expect("node index without a chunk");
        &chunk[(i & (CHUNK_SIZE as u32 - 1)) as usize]
    }

    pub fn stats(&self) -> TreeStats {
        *self.stats.lock().expect("stats lock")
    }

    fn set_stats(&self, f: impl FnOnce(&mut TreeStats)) {
        f(&mut self.stats.lock().expect("stats lock"));
    }

    fn alloc_node(&self) -> u32 {
        let i = self.count.fetch_add(1, Ordering::Relaxed);
        assert!(i as usize / CHUNK_SIZE < MAX_CHUNKS, "too many nodes");
        let slot = &self.chunks[(i >> CHUNK_BITS) as usize];
        if slot.get().is_none() {
            let _g = self.chunk_lock.lock().expect("chunk lock");
            if slot.get().is_none() {
                let mut chunk = Vec::with_capacity(CHUNK_SIZE);
                chunk.extend((0..CHUNK_SIZE).map(|_| Node::default()));
                let _ = slot.set(chunk.into_boxed_slice());
            }
        }
        self.node(i).reset();
        i
    }

    /// An empty tree with these scan roots, without reading the disk. Fill it in with
    /// [`Tree::apply_listing`] (demo data and tests).
    pub fn create(roots: &[String]) -> Tree {
        let t = Tree::new();
        let root = t.alloc_node();
        let r = t.node(root);
        r.set_parent(NONE);
        r.set_flags(F_DIR);
        for path in roots {
            let l = trimmed_len(path.as_bytes());
            let ci = t.alloc_node();
            let c = t.node(ci);
            c.set_flags(F_DIR);
            c.set_name(path[..l].into());
            t.link_child(root, ci);
        }
        t.touch();
        t
    }

    /// The raw (data-volume) absolute path of node `i`.
    pub fn raw_path(&self, i: u32) -> String {
        let mut stack = Vec::with_capacity(16);
        let mut cur = i;
        while cur != NONE {
            stack.push(self.node(cur).name().as_ref());
            cur = self.node(cur).parent();
        }
        let mut out = String::new();
        for name in stack.iter().rev() {
            if !out.is_empty() && !out.ends_with('/') {
                out.push('/');
            }
            out.push_str(name);
        }
        out
    }

    /// Deepest node on an absolute path; the bool says whether it is the path itself.
    /// `None` when the path is outside every scan root.
    pub fn find(&self, path: &[u8]) -> Option<(u32, bool)> {
        let mut len = path.len();
        while len > 1 && path[len - 1] == b'/' {
            len -= 1;
        }
        if len == 0 || self.count() == 0 {
            return None;
        }
        let p = &path[..len];
        let mut r = self.node(0).first_child();
        while r != NONE {
            let rn = self.node(r);
            let name = rn.name().as_bytes();
            // A root named "/" holds everything; another root holds what lies under its name.
            let pos = if name == b"/" {
                if p[0] != b'/' {
                    r = rn.next_sibling();
                    continue;
                }
                1
            } else {
                if !p.starts_with(name) {
                    r = rn.next_sibling();
                    continue;
                }
                if p.len() == name.len() {
                    return Some((r, true));
                }
                if p[name.len()] != b'/' {
                    r = rn.next_sibling();
                    continue;
                }
                name.len() + 1
            };
            let mut cur = r;
            let mut pos = pos;
            while pos < p.len() {
                let end = p[pos..]
                    .iter()
                    .position(|&b| b == b'/')
                    .map_or(p.len(), |e| pos + e);
                let comp = &p[pos..end];
                if !comp.is_empty() {
                    let mut next = NONE;
                    let mut c = self.node(cur).first_child();
                    while c != NONE {
                        let cn = self.node(c);
                        if cn.name().as_bytes() == comp {
                            next = c;
                            break;
                        }
                        c = cn.next_sibling();
                    }
                    if next == NONE {
                        return Some((cur, false));
                    }
                    cur = next;
                }
                pos = end + 1;
            }
            return Some((cur, true));
        }
        None
    }

    pub fn set_events(&self, id: u64, uuid: Option<[u8; 16]>) {
        self.set_stats(|s| {
            s.event_id = id;
            if let Some(u) = uuid {
                s.events_uuid = u;
            }
        });
    }

    /// Records that the tree matches the disk as of now.
    pub fn touch(&self) {
        self.set_stats(|s| s.created_at = unix_now());
    }

    fn link_child(&self, parent: u32, c: u32) {
        let p = self.node(parent);
        self.node(c).set_parent(parent);
        self.node(c).set_next_sibling(p.first_child());
        p.set_first_child(c);
    }

    fn totals_of(&self, i: u32) -> [u64; 5] {
        let x = self.node(i);
        [
            x.t_alloc(),
            x.t_shared(),
            x.t_logical(),
            x.t_files(),
            x.t_newest() as u64,
        ]
    }

    /// Adds (now - before) to every ancestor of `i`. Wrapping is intended.
    fn propagate(&self, i: u32, before: [u64; 5], now: [u64; 5]) {
        let mut p = self.node(i).parent();
        while p != NONE {
            let a = self.node(p);
            a.add_t_alloc(now[0].wrapping_sub(before[0]));
            a.add_t_shared(now[1].wrapping_sub(before[1]));
            a.add_t_logical(now[2].wrapping_sub(before[2]));
            a.add_t_files(now[3].wrapping_sub(before[3]));
            if now[4] as i64 > a.t_newest() {
                a.set_t_newest(now[4] as i64);
            }
            p = a.parent();
        }
        self.set_stats(|s| {
            s.shared_unique = s.shared_unique.wrapping_add(now[1].wrapping_sub(before[1]))
        });
    }

    fn recompute(&self, i: u32) {
        let x = self.node(i);
        x.set_t_alloc(x.alloc());
        x.set_t_shared(x.shared());
        x.set_t_logical(x.logical());
        x.set_t_files(x.nfiles() as u64);
        x.set_t_newest(x.mtime());
        let mut c = x.first_child();
        while c != NONE {
            let y = self.node(c);
            x.add_t_alloc(y.t_alloc());
            x.add_t_shared(y.t_shared());
            x.add_t_logical(y.t_logical());
            x.add_t_files(y.t_files());
            if y.t_newest() > x.t_newest() {
                x.set_t_newest(y.t_newest());
            }
            c = y.next_sibling();
        }
    }

    fn mark_detached(&self, i: u32) {
        let mut stack = vec![i];
        let mut n = 0;
        while let Some(j) = stack.pop() {
            let x = self.node(j);
            x.or_flags(F_DETACHED);
            n += 1;
            let mut c = x.first_child();
            while c != NONE {
                stack.push(c);
                c = self.node(c).next_sibling();
            }
        }
        self.set_stats(|s| s.detached += n);
    }

    /// Removes node and everything under it.
    pub fn remove(&self, i: u32) {
        if i == 0 || i >= self.count() {
            return;
        }
        let x = self.node(i);
        if x.flags() & F_DETACHED != 0 {
            return;
        }
        let before = self.totals_of(i);
        let p = x.parent();
        if p != NONE {
            // Find the link that points at `i` and skip it.
            let mut cur = self.node(p).first_child();
            if cur == i {
                self.node(p).set_first_child(x.next_sibling());
            } else {
                while cur != NONE {
                    let next = self.node(cur).next_sibling();
                    if next == i {
                        self.node(cur).set_next_sibling(x.next_sibling());
                        break;
                    }
                    cur = next;
                }
            }
            x.set_next_sibling(NONE);
        }
        self.propagate(i, before, [0; 5]);
        self.mark_detached(i);
    }

    /// Replaces the contents of node `i` with node `snode` of `src` (a fresh scan of the same path).
    pub fn replace(&self, i: u32, src: &Tree, snode: u32) {
        if i == 0 || i >= self.count() {
            return;
        }
        let x = self.node(i);
        if x.flags() & F_DETACHED != 0 {
            return;
        }
        let before = self.totals_of(i);
        let mut c = x.first_child();
        while c != NONE {
            let next = self.node(c).next_sibling();
            self.mark_detached(c);
            c = next;
        }
        x.set_first_child(NONE);
        let y = src.node(snode);
        x.set_flags(y.flags() & !(F_DETACHED | F_STALE));
        x.set_markers(y.markers());
        x.set_ino(y.ino());
        x.set_alloc(y.alloc());
        x.set_shared(y.shared());
        x.set_logical(y.logical());
        x.set_mtime(y.mtime());
        x.set_nfiles(y.nfiles());
        x.set_img_count(y.img_count());
        x.set_img_bytes(y.img_bytes());
        x.set_vid_bytes(y.vid_bytes());
        x.set_aud_bytes(y.aud_bytes());
        x.set_model_bytes(y.model_bytes());
        let mut c = y.first_child();
        while c != NONE {
            let yc = src.node(c);
            let d = self.graft(i, src, c, yc.name().to_owned().into());
            self.link_child(i, d);
            c = yc.next_sibling();
        }
        self.recompute(i);
        self.propagate(i, before, self.totals_of(i));
    }

    /// Copies src node `s` and its subtree into the tree, named `name`, with parent `parent`.
    /// The copy itself is not linked into the parent's child list.
    fn graft(&self, parent: u32, src: &Tree, s: u32, mut name: Box<str>) -> u32 {
        let mut stack = vec![(s, parent)];
        let mut top = NONE;
        while let Some((cur, dparent)) = stack.pop() {
            let d = self.alloc_node();
            let x = self.node(d);
            let y = src.node(cur);
            x.set_flags(y.flags() & !F_DETACHED);
            x.set_markers(y.markers());
            x.set_ino(y.ino());
            x.set_alloc(y.alloc());
            x.set_shared(y.shared());
            x.set_logical(y.logical());
            x.set_mtime(y.mtime());
            x.set_nfiles(y.nfiles());
            x.set_img_count(y.img_count());
            x.set_img_bytes(y.img_bytes());
            x.set_vid_bytes(y.vid_bytes());
            x.set_aud_bytes(y.aud_bytes());
            x.set_model_bytes(y.model_bytes());
            x.set_t_alloc(y.t_alloc());
            x.set_t_shared(y.t_shared());
            x.set_t_logical(y.t_logical());
            x.set_t_files(y.t_files());
            x.set_t_newest(y.t_newest());
            x.set_parent(dparent);
            if top == NONE {
                top = d;
                x.set_name(std::mem::take(&mut name));
            } else {
                x.set_name(y.name().to_owned().into());
                self.link_child(dparent, d);
            }
            let mut c = y.first_child();
            while c != NONE {
                stack.push((c, d));
                c = src.node(c).next_sibling();
            }
        }
        top
    }

    /// Makes directory node `node` match `l`. For subdirectory i, `src_nodes[i]` is a node in
    /// `src` holding a fresh scan of it, or `NONE` to keep the existing child of that name
    /// when its inode still matches. Ancestor totals are updated.
    pub fn apply_listing(&self, node: u32, l: &Listing, src: Option<(&Tree, &[u32])>) {
        if node == 0 || node >= self.count() {
            return;
        }
        let x = self.node(node);
        if x.flags() & F_DETACHED != 0 {
            return;
        }
        let before = self.totals_of(node);

        // Old children keyed by (is a directory?, name).
        let mut kids: Vec<(bool, &str, u32, bool)> = Vec::new();
        let mut c = x.first_child();
        while c != NONE {
            let y = self.node(c);
            kids.push((y.flags() & F_DIR != 0, y.name(), c, false));
            c = y.next_sibling();
        }
        kids.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));

        x.set_markers(l.markers);
        x.set_ino(l.ino);
        x.set_alloc(l.alloc);
        x.set_shared(l.shared);
        x.set_logical(l.logical);
        x.set_mtime(l.mtime);
        x.set_nfiles(l.nfiles);
        x.set_img_count(l.img_count);
        x.set_img_bytes(l.img_bytes);
        x.set_vid_bytes(l.vid_bytes);
        x.set_aud_bytes(l.aud_bytes);
        x.set_model_bytes(l.model_bytes);
        x.set_flags(x.flags() & !(F_DENIED | F_DATALESS | F_STALE));
        x.set_first_child(NONE);

        for e in &l.bigs {
            let key = (false, e.name.as_str());
            let old = kids
                .binary_search_by(|k| (k.0, k.1).cmp(&key))
                .ok()
                .filter(|&k| !kids[k].3);
            let ci = match old {
                Some(k) => {
                    kids[k].3 = true;
                    kids[k].2
                }
                None => {
                    let ci = self.alloc_node();
                    let nc = self.node(ci);
                    nc.set_name(e.name.clone().into());
                    ci
                }
            };
            let nc = self.node(ci);
            nc.set_flags(e.flags);
            nc.set_markers(0);
            nc.set_ino(e.ino);
            nc.set_alloc(e.alloc);
            nc.set_shared(e.shared);
            nc.set_logical(e.logical);
            nc.set_mtime(e.mtime);
            nc.set_nfiles(1);
            nc.set_t_alloc(e.alloc);
            nc.set_t_shared(e.shared);
            nc.set_t_logical(e.logical);
            nc.set_t_newest(e.mtime);
            nc.set_t_files(1);
            nc.set_first_child(NONE);
            self.link_child(node, ci);
        }

        let (src, src_nodes) = match src {
            Some((s, n)) => (Some(s), Some(n)),
            None => (None, None),
        };
        for (k, e) in l.subs.iter().enumerate() {
            let fresh = src_nodes.and_then(|n| (n[k] != NONE).then(|| (src.expect("src"), n[k])));
            let key = (true, e.name.as_str());
            let old = kids
                .binary_search_by(|kk| (kk.0, kk.1).cmp(&key))
                .ok()
                .filter(|&kk| !kids[kk].3);
            let ci = if let Some((s, sn)) = fresh {
                self.graft(node, s, sn, e.name.clone().into())
            } else if let Some(kk) = old.filter(|&kk| self.node(kids[kk].2).ino() == e.ino) {
                kids[kk].3 = true;
                kids[kk].2
            } else {
                // Not scanned (dataless, or no scan was provided): an empty placeholder.
                let ci = self.alloc_node();
                let nc = self.node(ci);
                nc.set_name(e.name.clone().into());
                nc.set_flags(F_DIR | (e.flags & (F_DATALESS | F_COLLAPSED | F_PACKAGE)));
                nc.set_ino(e.ino);
                nc.set_mtime(if e.flags & F_DATALESS != 0 {
                    e.mtime
                } else {
                    0
                });
                nc.set_t_newest(nc.mtime());
                ci
            };
            self.link_child(node, ci);
        }

        for k in &kids {
            if !k.3 {
                self.node(k.2).set_next_sibling(NONE);
                self.mark_detached(k.2);
            }
        }
        self.recompute(node);
        self.propagate(node, before, self.totals_of(node));

        // The parent's own mtime includes this directory's mtime as one of its entries.
        let mut p = x.parent();
        if p != NONE && p != 0 && l.self_mtime > self.node(p).mtime() {
            self.node(p).set_mtime(l.self_mtime);
            while p != NONE {
                if self.node(p).t_newest() < l.self_mtime {
                    self.node(p).set_t_newest(l.self_mtime);
                }
                p = self.node(p).parent();
            }
        }
    }

    // ---- persistence

    /// Builds a compacted copy containing only reachable nodes, freeing detached nodes and names.
    pub fn compact(&self) -> Tree {
        let (order, map) = self.preorder();
        let n = order.len();
        let t = Tree::new();
        let mut ci = 0;
        let mut idx = 0;
        while idx < n {
            let end = (idx + CHUNK_SIZE).min(n);
            let mut chunk: Vec<Node> = Vec::with_capacity(CHUNK_SIZE);
            for &old_i in &order[idx..end] {
                let x = self.node(old_i);
                let remap = |v: u32| if v == NONE { NONE } else { map[v as usize] };
                let nd = Node::default();
                nd.set_parent(remap(x.parent()));
                nd.set_first_child(remap(x.first_child()));
                nd.set_next_sibling(remap(x.next_sibling()));
                nd.set_flags(x.flags() & !F_DETACHED);
                nd.set_markers(x.markers());
                nd.set_name(x.name().to_owned().into_boxed_str());
                nd.set_ino(x.ino());
                nd.set_alloc(x.alloc());
                nd.set_shared(x.shared());
                nd.set_logical(x.logical());
                nd.set_mtime(x.mtime());
                nd.set_nfiles(x.nfiles());
                nd.set_img_count(x.img_count());
                nd.set_img_bytes(x.img_bytes());
                nd.set_vid_bytes(x.vid_bytes());
                nd.set_aud_bytes(x.aud_bytes());
                nd.set_model_bytes(x.model_bytes());
                nd.set_t_alloc(x.t_alloc());
                nd.set_t_shared(x.t_shared());
                nd.set_t_logical(x.t_logical());
                nd.set_t_files(x.t_files());
                nd.set_t_newest(x.t_newest());
                chunk.push(nd);
            }
            chunk.resize_with(CHUNK_SIZE, Node::default);
            let _ = t.chunks[ci].set(chunk.into_boxed_slice());
            ci += 1;
            idx = end;
        }
        t.count.store(n as u32, Ordering::Relaxed);
        let mut stats = self.stats();
        stats.node_count = n as u32;
        stats.detached = 0;
        *t.stats.lock().expect("stats lock") = stats;
        t
    }

    /// Writes only reachable nodes, in pre-order (parents before children), which also drops
    /// whatever live updates detached. Streamed through a BufWriter to avoid doubling RAM.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        use std::io::{BufWriter, Write};

        let (order, map) = self.preorder();
        let mut names_len: usize = 0;
        for &i in &order {
            names_len += self.node(i).name().len() + 1;
        }
        let mut stats = self.stats();
        stats.node_count = order.len() as u32;
        stats.detached = 0;

        let mut h: Vec<u8> = Vec::with_capacity(HEADER_LEN);
        h.extend_from_slice(MAGIC);
        h.extend_from_slice(&(order.len() as u32).to_le_bytes());
        h.extend_from_slice(&(NODE_REC as u32).to_le_bytes());
        h.extend_from_slice(&(names_len as u64).to_le_bytes());
        let p = |h: &mut Vec<u8>, v: u64| h.extend_from_slice(&v.to_le_bytes());
        p(&mut h, stats.node_count as u64);
        p(&mut h, stats.shared_unique);
        p(&mut h, stats.denied_dirs);
        p(&mut h, stats.files);
        p(&mut h, stats.dirs);
        p(&mut h, stats.scan_seconds.to_bits());
        p(&mut h, stats.created_at.to_bits());
        p(&mut h, stats.threads as u64);
        p(&mut h, stats.event_id);
        h.extend_from_slice(&stats.events_uuid);
        p(&mut h, stats.detached);
        debug_assert_eq!(h.len(), HEADER_LEN);

        let tmp = format!("{}.tmp", path.display());
        {
            let file = File::create(&tmp)?;
            let mut w = BufWriter::with_capacity(256 * 1024, file);
            w.write_all(&h)?;
            let mut name_off: u32 = 0;
            for &i in &order {
                let x = self.node(i);
                let remap = |v: u32| if v == NONE { NONE } else { map[v as usize] };
                let name = x.name().as_bytes();
                let mut r = Rec::default();
                r.u32_at(0, remap(x.parent()));
                r.u32_at(1, remap(x.first_child()));
                r.u32_at(2, remap(x.next_sibling()));
                r.u32_at(3, x.flags());
                r.u32_at(4, x.markers());
                r.u32_at(5, name_off);
                r.u64_at(6, x.ino());
                r.u64_at(8, x.alloc());
                r.u64_at(10, x.shared());
                r.u64_at(12, x.logical());
                r.i64_at(14, x.mtime());
                r.u32_at(22, x.nfiles());
                r.u32_at(23, x.img_count());
                r.u64_at(24, x.img_bytes());
                r.u64_at(26, x.vid_bytes());
                r.u64_at(28, x.aud_bytes());
                r.u64_at(30, x.model_bytes());
                r.u64_at(32, x.t_alloc());
                r.u64_at(34, x.t_shared());
                r.u64_at(36, x.t_logical());
                r.u64_at(38, x.t_files());
                r.i64_at(40, x.t_newest());
                w.write_all(&r.0)?;
                name_off = name_off.wrapping_add(name.len() as u32 + 1);
            }
            for &i in &order {
                w.write_all(self.node(i).name().as_bytes())?;
                w.write_all(&[0])?;
            }
            w.flush()?;
        }
        std::fs::rename(&tmp, path)
    }

    /// Nodes in pre-order (parents before children), and old index → pre-order position.
    fn preorder(&self) -> (Vec<u32>, Vec<u32>) {
        let total = self.count();
        let mut map = vec![NONE; total as usize];
        let mut order = Vec::with_capacity(total as usize);
        let mut stack = Vec::new();
        if total > 0 {
            stack.push(0u32);
        }
        while let Some(i) = stack.pop() {
            map[i as usize] = order.len() as u32;
            order.push(i);
            let mut c = self.node(i).first_child();
            while c != NONE {
                stack.push(c);
                c = self.node(c).next_sibling();
            }
        }
        (order, map)
    }

    /// Loads a snapshot an earlier run saved. Streams fixed-size node records chunk-by-chunk
    /// so peak RSS stays close to the final `Tree` size instead of holding the whole file twice.
    pub fn load(path: &Path) -> std::io::Result<Tree> {
        let bad = || std::io::Error::new(std::io::ErrorKind::InvalidData, "not a Broom index");
        let file = File::open(path)?;
        let file_len = file.metadata()?.len() as usize;
        if file_len < HEADER_LEN {
            return Err(bad());
        }
        let mut reader = BufReader::with_capacity(256 * 1024, file);
        let mut h = [0u8; HEADER_LEN];
        reader.read_exact(&mut h).map_err(|_| bad())?;
        if &h[0..8] != MAGIC {
            return Err(bad());
        }
        let n = u32::from_le_bytes(h[8..12].try_into().expect("4 bytes")) as usize;
        let rec_size = u32::from_le_bytes(h[12..16].try_into().expect("4 bytes")) as usize;
        let names_len = u64::from_le_bytes(h[16..24].try_into().expect("8 bytes")) as usize;
        if rec_size != NODE_REC || n > MAX_CHUNKS * CHUNK_SIZE {
            return Err(bad());
        }
        let nodes_bytes = n.checked_mul(NODE_REC).ok_or_else(bad)?;
        let total_needed = HEADER_LEN
            .checked_add(nodes_bytes)
            .and_then(|x| x.checked_add(names_len))
            .ok_or_else(bad)?;
        if file_len < total_needed {
            return Err(bad());
        }
        let gu64 = |o: usize| u64::from_le_bytes(h[o..o + 8].try_into().expect("8 bytes"));
        let stats = TreeStats {
            node_count: gu64(24) as u32,
            shared_unique: gu64(32),
            denied_dirs: gu64(40),
            files: gu64(48),
            dirs: gu64(56),
            scan_seconds: f64::from_bits(gu64(64)),
            created_at: f64::from_bits(gu64(72)),
            threads: gu64(80) as u32,
            event_id: gu64(88),
            events_uuid: h[96..112].try_into().expect("16 bytes"),
            detached: gu64(112),
        };

        // Read the compact names blob (~10-15% of file size) first, then stream node records
        // chunk-by-chunk (~688 KiB per chunk) instead of reading the entire file into RAM.
        reader.seek(SeekFrom::Start((HEADER_LEN + nodes_bytes) as u64))?;
        let mut names = vec![0u8; names_len];
        reader.read_exact(&mut names).map_err(|_| bad())?;
        reader.seek(SeekFrom::Start(HEADER_LEN as u64))?;

        let t = Tree::new();
        let mut rec_buf = vec![0u8; CHUNK_SIZE * NODE_REC];
        let mut remaining = n;
        let mut ci = 0usize;
        while remaining > 0 {
            let take = remaining.min(CHUNK_SIZE);
            let slice_bytes = &mut rec_buf[..take * NODE_REC];
            reader.read_exact(slice_bytes).map_err(|_| bad())?;
            let rec_chunks = slice_bytes.as_chunks::<NODE_REC>().0;
            let mut chunk: Vec<Node> = Vec::with_capacity(CHUNK_SIZE);
            for r in rec_chunks {
                let rec = Rec(*r);
                let name_off = rec.u32(5) as usize;
                let start = names.get(name_off..).ok_or_else(bad)?;
                let end = start.iter().position(|&b| b == 0).unwrap_or(start.len());
                let nd = Node::default();
                nd.set_parent(rec.u32(0));
                nd.set_first_child(rec.u32(1));
                nd.set_next_sibling(rec.u32(2));
                nd.set_flags(rec.u32(3));
                nd.set_markers(rec.u32(4));
                nd.set_name(
                    String::from_utf8_lossy(&start[..end])
                        .into_owned()
                        .into_boxed_str(),
                );
                nd.set_ino(rec.u64(6));
                nd.set_alloc(rec.u64(8));
                nd.set_shared(rec.u64(10));
                nd.set_logical(rec.u64(12));
                nd.set_mtime(rec.i64(14));
                nd.set_nfiles(rec.u32(22));
                nd.set_img_count(rec.u32(23));
                nd.set_img_bytes(rec.u64(24));
                nd.set_vid_bytes(rec.u64(26));
                nd.set_aud_bytes(rec.u64(28));
                nd.set_model_bytes(rec.u64(30));
                nd.set_t_alloc(rec.u64(32));
                nd.set_t_shared(rec.u64(34));
                nd.set_t_logical(rec.u64(36));
                nd.set_t_files(rec.u64(38));
                nd.set_t_newest(rec.i64(40));
                chunk.push(nd);
            }
            chunk.resize_with(CHUNK_SIZE, Node::default);
            let _ = t.chunks[ci].set(chunk.into_boxed_slice());
            ci += 1;
            remaining -= take;
        }
        t.count.store(n as u32, Ordering::Relaxed);
        *t.stats.lock().expect("stats lock") = stats;
        Ok(t)
    }
}

/// A fixed-size on-disk node record, read and written by 4-byte slot.
#[derive(Clone, Copy)]
struct Rec([u8; NODE_REC]);

impl Default for Rec {
    fn default() -> Self {
        Rec([0; NODE_REC])
    }
}

impl Rec {
    fn u32(&self, slot: usize) -> u32 {
        u32::from_le_bytes(self.0[slot * 4..slot * 4 + 4].try_into().expect("4 bytes"))
    }
    fn u64(&self, slot: usize) -> u64 {
        u64::from_le_bytes(self.0[slot * 4..slot * 4 + 8].try_into().expect("8 bytes"))
    }
    fn i64(&self, slot: usize) -> i64 {
        self.u64(slot) as i64
    }
    fn u32_at(&mut self, slot: usize, v: u32) {
        self.0[slot * 4..slot * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    fn u64_at(&mut self, slot: usize, v: u64) {
        self.0[slot * 4..slot * 4 + 8].copy_from_slice(&v.to_le_bytes());
    }
    fn i64_at(&mut self, slot: usize, v: i64) {
        self.u64_at(slot, v as u64);
    }
}

const MAGIC: &[u8; 8] = b"BRMIDX04";
/// 42 slots of 4 bytes.
const NODE_REC: usize = 168;
const HEADER_LEN: usize = 120;

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

fn trimmed_len(b: &[u8]) -> usize {
    let mut l = b.len();
    while l > 1 && b[l - 1] == b'/' {
        l -= 1;
    }
    l
}

// ---- listing (one directory level, for live updates)

/// One entry of a directory listing: a big file, or a subdirectory.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    /// `F_FILE` or `F_DIR`, plus the flags a full scan would set.
    pub flags: u32,
    pub ino: u64,
    /// Files only.
    pub alloc: u64,
    pub shared: u64,
    pub logical: u64,
    pub mtime: i64,
}

/// One directory level as it is on disk now.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    /// The directory itself.
    pub ino: u64,
    /// Its own mtime, as its parent's listing would show it.
    pub self_mtime: i64,
    pub markers: u32,
    /// A full scan would fold this directory (it is a venv).
    pub collapse_self: bool,
    /// Its small files, as a directory node's own values.
    pub alloc: u64,
    pub shared: u64,
    pub logical: u64,
    pub mtime: i64,
    pub img_bytes: u64,
    pub vid_bytes: u64,
    pub aud_bytes: u64,
    pub model_bytes: u64,
    pub nfiles: u32,
    pub img_count: u32,
    /// Files at or above the big-file threshold.
    pub bigs: Vec<Entry>,
    pub subs: Vec<Entry>,
}

/// Lists one directory. `dev` (when not 0) is the device it must be on: another one is `EXDEV`.
pub fn list_dir(path: &str, dev: u32, opts: &ScanOptions) -> std::io::Result<Listing> {
    let mut buf = vec![0u8; sys::BULK_BUF];
    list_dir_with_buf(path, dev, opts, &mut buf)
}

/// Same as `list_dir`, reusing a caller-owned `getattrlistbulk` scratch buffer.
pub fn list_dir_with_buf(
    path: &str,
    dev: u32,
    opts: &ScanOptions,
    buf: &mut [u8],
) -> std::io::Result<Listing> {
    sys::disable_dataless_materialization();
    let oflags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let file = open_path(path, oflags)
        .map(|fd| unsafe { File::from_raw_fd(fd) })
        .ok_or_else(sys::errno)?;
    let st = file.metadata()?;
    if dev != 0 && st.dev() as u32 != dev {
        return Err(std::io::Error::from_raw_os_error(libc::EXDEV));
    }
    let threshold = big_threshold(opts);
    let d = read_dir(
        file.as_raw_fd(),
        sys::scanner_attrlist(opts.want_private),
        threshold,
        false,
        None,
        None,
        0,
        buf,
    )?;
    let name = path
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .unwrap_or(path);
    let collapse_self = !opts.no_collapse && d.markers & M_PYVENV_CFG != 0;
    let children_collapse = !opts.no_collapse
        && !collapse_self
        && (d.markers & M_CACHEDIR_TAG != 0 || is_children_collapse_name(name));
    let mut subs = Vec::with_capacity(d.subs.len());
    for sd in d.subs {
        let mut fl = F_DIR | sd.flags;
        if fl & F_DATALESS == 0 {
            fl |= subdir_flags(opts.no_collapse, children_collapse, &sd.name);
        }
        subs.push(Entry {
            name: sd.name,
            flags: fl,
            ino: sd.ino,
            alloc: 0,
            shared: 0,
            logical: 0,
            mtime: sd.mtime,
        });
    }
    Ok(Listing {
        ino: st.ino(),
        self_mtime: st.mtime(),
        markers: d.markers,
        collapse_self,
        alloc: d.a.alloc,
        shared: d.a.shared,
        logical: d.a.logical,
        mtime: d.a.mtime,
        img_bytes: d.a.img_bytes,
        vid_bytes: d.a.vid_bytes,
        aud_bytes: d.a.aud_bytes,
        model_bytes: d.a.model_bytes,
        nfiles: d.a.files as u32,
        img_count: d.a.img_count,
        bigs: d
            .bigs
            .into_iter()
            .map(|b| Entry {
                name: b.name,
                flags: b.flags,
                ino: b.ino,
                alloc: b.alloc,
                shared: b.shared,
                logical: b.logical,
                mtime: b.mtime,
            })
            .collect(),
        subs,
    })
}

#[derive(Clone, Default)]
struct Acc {
    alloc: u64,
    shared: u64,
    logical: u64,
    files: u64,
    img_bytes: u64,
    vid_bytes: u64,
    aud_bytes: u64,
    model_bytes: u64,
    img_count: u32,
    mtime: i64,
    /// Alloc of shared files that started a group (counted once for the whole tree).
    new_shared: u64,
}

#[derive(Default)]
struct DirScan {
    a: Acc,
    markers: u32,
    subs: Vec<Subdir>,
    bigs: Vec<BigFile>,
}

struct Subdir {
    name: String,
    flags: u32,
    ino: u64,
    mtime: i64,
}

struct BigFile {
    name: String,
    flags: u32,
    ino: u64,
    alloc: u64,
    shared: u64,
    logical: u64,
    mtime: i64,
}

// ---- name classification

pub const IMG_EXT: &[&str] = &[
    "jpg", "jpeg", "png", "webp", "tif", "tiff", "exr", "dpx", "bmp", "heic", "tga",
];
pub const VID_EXT: &[&str] = &["mp4", "mov", "mkv", "webm", "avi", "m4v", "mxf", "prores"];
pub const AUD_EXT: &[&str] = &[
    "wav", "mp3", "m4a", "aac", "flac", "aif", "aiff", "ogg", "caf",
];
pub const MODEL_EXT: &[&str] = &[
    "gguf",
    "safetensors",
    "ckpt",
    "pt",
    "pth",
    "onnx",
    "mlmodel",
    "npz",
    "h5",
];
pub const PKG_EXT: &[&str] = &[
    "app",
    "framework",
    "bundle",
    "plugin",
    "appex",
    "xpc",
    "kext",
    "xcarchive",
    "dsym",
    "photoslibrary",
    "musiclibrary",
    "imovielibrary",
    "fcpbundle",
    "tvlibrary",
    "logicx",
    "xcframework",
    "sparsebundle",
    "lrdata",
    "docarchive",
    "playground",
    "xcassets",
];

/// Names of folders a full scan folds into one node.
pub const COLLAPSE_NAMES: &[&str] = &[
    "node_modules",
    ".git",
    "__pycache__",
    ".venv",
    ".tox",
    ".nox",
    ".next",
    ".nuxt",
    ".turbo",
    ".gradle",
    ".build",
    ".mypy_cache",
    ".pytest_cache",
    ".ruff_cache",
    ".parcel-cache",
    "_cacache",
    ".svelte-kit",
    ".angular",
    ".dart_tool",
    "Pods",
];

pub fn is_collapse_name(n: &str) -> bool {
    COLLAPSE_NAMES.contains(&n)
}

pub fn is_children_collapse_name(n: &str) -> bool {
    n == "DerivedData"
}

/// The part after the last dot; None for a dotfile (`/.bashrc`) or a name without one.
pub fn ext_of(name: &str) -> Option<&str> {
    let i = name.rfind('.')?;
    (i > 0).then(|| &name[i + 1..])
}

#[inline]
fn ext_in(e: &str, list: &[&str]) -> bool {
    e.len() <= 15 && list.iter().any(|x| e.eq_ignore_ascii_case(x))
}

/// The marker bit a well-known name sets on the folder that holds it.
pub fn marker_for(n: &str, is_dir: bool) -> u32 {
    match n {
        ".git" => return M_GIT,
        ".gitignore" if !is_dir => return M_GITIGNORE,
        "package.json" => return M_PACKAGE_JSON,
        "pyproject.toml" => return M_PYPROJECT,
        "pyvenv.cfg" => return M_PYVENV_CFG,
        "pnpm-lock.yaml" => return M_LOCK_PNPM,
        "package-lock.json" => return M_LOCK_NPM,
        "poetry.lock" => return M_LOCK_POETRY,
        "pom.xml" => return M_POM_XML,
        "pubspec.yaml" => return M_PUBSPEC,
        "Cargo.toml" => return M_CARGO_TOML,
        "Cargo.lock" => return M_LOCK_CARGO,
        "CACHEDIR.TAG" => return M_CACHEDIR_TAG,
        "CMakeLists.txt" => return M_CMAKE,
        "go.mod" => return M_GO_MOD,
        "Package.swift" => return M_PACKAGE_SWIFT,
        "yarn.lock" => return M_LOCK_YARN,
        "bun.lockb" | "bun.lock" => return M_LOCK_BUN,
        "build.gradle" | "build.gradle.kts" => return M_GRADLE,
        "uv.lock" => return M_LOCK_UV,
        "requirements.txt" => return M_REQUIREMENTS,
        "setup.py" => return M_SETUP_PY,
        "Gemfile" => return M_GEMFILE,
        _ => {}
    }
    if is_dir && (n.ends_with(".xcodeproj") || n.ends_with(".xcworkspace")) {
        return M_XCODEPROJ;
    }
    0
}

/// Flags a full scan gives a subdirectory named `name`.
fn subdir_flags(no_collapse: bool, children_collapse: bool, name: &str) -> u32 {
    if no_collapse {
        return 0;
    }
    let pkg = ext_of(name).is_some_and(|e| ext_in(e, PKG_EXT));
    let mut f = if pkg { F_PACKAGE } else { 0 };
    if children_collapse || pkg || is_collapse_name(name) {
        f |= F_COLLAPSED;
    }
    f
}

// ---- directory reading

fn join_path(dir: &str, name: &str) -> String {
    let mut p = String::with_capacity(dir.len() + name.len() + 1);
    p.push_str(dir);
    if !dir.ends_with('/') {
        p.push('/');
    }
    p.push_str(name);
    p
}

struct Cur<'a> {
    b: &'a [u8],
    o: usize,
    bad: bool,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        match self.b.get(self.o..self.o + n) {
            Some(s) => {
                self.o += n;
                s
            }
            None => {
                self.bad = true;
                &[]
            }
        }
    }
    fn u32(&mut self) -> u32 {
        let s = self.take(4);
        if s.len() == 4 {
            u32::from_ne_bytes(s.try_into().expect("4 bytes"))
        } else {
            0
        }
    }
    fn u64(&mut self) -> u64 {
        let s = self.take(8);
        if s.len() == 8 {
            u64::from_ne_bytes(s.try_into().expect("8 bytes"))
        } else {
            0
        }
    }
}

fn big_threshold(opts: &ScanOptions) -> u64 {
    if opts.big_file_threshold == 0 {
        BIG_FILE
    } else {
        opts.big_file_threshold
    }
}

/// Reads every entry of an open directory. `sink` collects every clone / hard-link member
/// for `node` (targeted scans only). Reuses `buf` to avoid per-directory 128 KiB allocations.
#[allow(clippy::too_many_arguments)]
fn read_dir(
    fd: RawFd,
    mut al: libc::attrlist,
    big_threshold: u64,
    collapsed: bool,
    shards: Option<&Shards>,
    mut sink: Option<&mut Vec<SharedRec>>,
    node: u32,
    buf: &mut [u8],
) -> std::io::Result<DirScan> {
    let mut d = DirScan::default();
    let mut a = Acc::default();
    let mut markers = 0u32;
    sys::getattrlistbulk_dir_with_buf(fd, &mut al, buf, |entry| {
        let mut c = Cur {
            b: entry,
            o: 0,
            bad: false,
        };
        let common = c.u32();
        let _vol = c.u32();
        let _dir = c.u32();
        let _file = c.u32();
        let fork = c.u32();
        let err = if common & sys::ATTR_CMN_ERROR != 0 {
            c.u32()
        } else {
            0
        };
        let name_bytes = if common & libc::ATTR_CMN_NAME != 0 {
            let base = c.o;
            let off = c.u32() as i32;
            let len = c.u32();
            let s = c.b.get(
                base.wrapping_add(off as usize)
                    ..base.wrapping_add(off as usize) + len.saturating_sub(1) as usize,
            );
            match s {
                Some(s) if !s.is_empty() => Some(s),
                _ => None,
            }
        } else {
            None
        };
        let Some(name_bytes) = (if c.bad || err != 0 { None } else { name_bytes }) else {
            return;
        };
        // Borrow UTF-8 filenames directly with zero heap allocation; only allocate when stored.
        let name_cow: Cow<'_, str> = String::from_utf8_lossy(name_bytes);
        let name: &str = &name_cow;
        if name.is_empty() {
            return;
        }
        let kind = c.u32();
        let mtime = c.u64() as i64;
        let _nsec = c.u64();
        let bsdflags = c.u32();
        let ino = c.u64();
        let nlink = c.u32();
        let alloc = c.u64();
        let dlen = c.u64();
        let mut priv_size = 0;
        if fork & libc::ATTR_CMNEXT_PRIVATESIZE != 0 {
            priv_size = c.u64();
        }
        let _ = priv_size;
        let cloneid = c.u64();
        let ef = c.u64();
        let refcnt = c.u32();

        let is_dir = kind == sys::VDIR;
        if !collapsed {
            markers |= marker_for(name, is_dir);
        }
        if is_dir {
            let mut flags = 0;
            if bsdflags & sys::SF_DATALESS != 0 {
                flags |= F_DATALESS;
            }
            if mtime > a.mtime {
                a.mtime = mtime;
            }
            d.subs.push(Subdir {
                name: name_cow.into_owned(),
                flags,
                ino,
                mtime,
            });
            return;
        }
        if kind != sys::VREG && kind != sys::VLNK {
            return;
        }
        a.files += 1;
        if mtime > a.mtime {
            a.mtime = mtime;
        }
        a.logical += dlen;

        let cloned = ef & sys::EF_SHARES_ALL_BLOCKS != 0 && cloneid != 0;
        let mut shared = false;
        let mut key = 0;
        let mut refs = 0;
        if cloned {
            shared = true;
            key = cloneid;
            refs = refcnt;
        } else if kind == sys::VREG && nlink > 1 {
            shared = true;
            key = ino | HL_TAG;
            refs = nlink;
        }
        // Shared data is split evenly across its members, so subtree sizes add up to real disk
        // usage whatever the scan order. A clone that is also hard-linked counts once per name.
        let mut parts = if refs > 1 { refs as u64 } else { 1 };
        if cloned && nlink > 1 {
            parts *= nlink as u64;
        }
        let share = if shared { alloc / parts } else { 0 };
        if shared && shards.is_some_and(|s| s.insert(key)) {
            a.new_shared += alloc;
        }
        if shared && let Some(sink) = sink.as_mut() {
            sink.push(SharedRec {
                key,
                ino,
                alloc,
                refs,
                node,
            });
        }

        if let Some(ext) = ext_of(name) {
            if ext_in(ext, IMG_EXT) {
                a.img_count += 1;
                a.img_bytes += alloc;
            } else if ext_in(ext, VID_EXT) {
                a.vid_bytes += alloc;
                if !collapsed {
                    markers |= M_VIDEO_FILE;
                }
            } else if ext_in(ext, AUD_EXT) {
                a.aud_bytes += alloc;
            } else if ext_in(ext, MODEL_EXT) {
                a.model_bytes += alloc;
            } else if !collapsed && ext.eq_ignore_ascii_case("blend") {
                markers |= M_BLEND;
            }
        }

        if !collapsed && alloc >= big_threshold {
            let mut fl = F_FILE;
            if shared {
                fl |= F_SHARED;
            }
            if ef & sys::EF_IS_SPARSE != 0 || (dlen > 64 << 20 && alloc < dlen / 2) {
                fl |= F_SPARSE;
            }
            if ef & sys::EF_IS_PURGEABLE != 0 {
                fl |= F_PURGEABLE;
            }
            if kind == sys::VLNK {
                fl |= F_SYMLINK;
            }
            d.bigs.push(BigFile {
                name: name_cow.into_owned(),
                flags: fl,
                ino,
                alloc: if shared { 0 } else { alloc },
                shared: share,
                logical: dlen,
                mtime,
            });
        } else if shared {
            a.shared += share;
        } else {
            a.alloc += alloc;
        }
    })?;
    d.a = a;
    d.markers = markers;
    Ok(d)
}

// ---- scanning

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    /// This directory's own subtree folds into it.
    SelfCollapse,
    /// Everything beneath folds into the collapse target.
    Collapsed,
}

struct Task {
    path: String,
    /// An open handle on the parent, shared with this directory's siblings.
    parent: Option<Arc<File>>,
    /// Where the leaf name starts in `path`.
    name_off: usize,
    /// Its own node, or the collapse target.
    node: u32,
    dev: u32,
    mode: Mode,
}

/// Stops a running scan from another thread; `scan` then returns None.
#[derive(Clone, Default)]
pub struct Cancellation(Arc<AtomicBool>);

impl Cancellation {
    pub fn new() -> Self {
        Self::default()
    }

    /// After this, a running scan ends as soon as it can, and one that has not started returns nothing.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Cache-line padded shard to avoid false sharing across worker threads.
#[derive(Debug)]
#[repr(align(64))]
struct PaddedShard(Mutex<HashSet<u64>>);

/// The 64 hash sets that tell a shared group's first member from the rest.
struct Shards(Box<[PaddedShard; 64]>);

impl Shards {
    fn new() -> Self {
        Shards(
            (0..64)
                .map(|_| PaddedShard(Mutex::new(HashSet::new())))
                .collect::<Vec<_>>()
                .into_boxed_slice()
                .try_into()
                .expect("64"),
        )
    }

    /// True when the key was not present.
    fn insert(&self, key: u64) -> bool {
        self.0[(mix64(key) % 64) as usize]
            .0
            .lock()
            .expect("shard lock")
            .insert(key)
    }
}

struct Shared {
    queue: Mutex<(Vec<Task>, usize)>,
    signal: Condvar,
    shards: Shards,
    shared_unique: AtomicU64,
    p_files: AtomicU64,
    p_dirs: AtomicU64,
    p_bytes: AtomicU64,
    p_denied: AtomicU64,
    cancel: Arc<AtomicBool>,
}

struct Worker<'a> {
    sh: &'a Shared,
    tree: &'a Tree,
    al: libc::attrlist,
    opts: &'a ScanOptions,
    threshold: u64,
    recs: Mutex<Vec<SharedRec>>,
}

fn push_tasks(sh: &Shared, ts: Vec<Task>) {
    let n = ts.len();
    if n == 0 {
        return;
    }
    let mut q = sh.queue.lock().expect("queue lock");
    q.0.extend(ts);
    q.1 += n;
    drop(q);
    sh.signal.notify_all();
}

impl<'a> Worker<'a> {
    fn run(&self) {
        let mut bulk_buf = vec![0u8; sys::BULK_BUF];
        let mut local_recs = Vec::new();
        loop {
            let task = {
                let mut q = sh_lock(&self.sh.queue);
                while q.0.is_empty() && q.1 > 0 && !self.sh.cancel.load(Ordering::Relaxed) {
                    q = self
                        .sh
                        .signal
                        .wait_timeout(q, Duration::from_millis(50))
                        .expect("queue lock")
                        .0;
                }
                if self.sh.cancel.load(Ordering::Relaxed) {
                    break;
                }
                q.0.pop()
            };
            let Some(task) = task else { break };
            self.process_dir(task, &mut bulk_buf, &mut local_recs);
            let done = {
                let mut q = sh_lock(&self.sh.queue);
                q.1 -= 1;
                q.1 == 0
            };
            if done {
                self.sh.signal.notify_all();
            }
        }
        if !local_recs.is_empty() {
            self.recs.lock().expect("recs lock").append(&mut local_recs);
        }
    }

    fn process_dir(&self, tk: Task, bulk_buf: &mut [u8], local_recs: &mut Vec<SharedRec>) {
        let tree = self.tree;
        let collapsed = tk.mode == Mode::Collapsed;
        let own = tree.node(tk.node);

        let fd = match open_task_dir(&tk) {
            Some(fd) => fd,
            None => {
                self.sh.p_denied.fetch_add(1, Ordering::Relaxed);
                if !collapsed {
                    own.or_flags(F_DENIED);
                }
                return;
            }
        };
        let st = fd.metadata().ok();
        if st.as_ref().is_none_or(|m| m.dev() as u32 != tk.dev) {
            if !collapsed {
                own.or_flags(F_MOUNTPOINT);
            }
            return;
        }
        self.sh.p_dirs.fetch_add(1, Ordering::Relaxed);

        let sink = if self.opts.collect_shared {
            Some(local_recs)
        } else {
            None
        };
        let d = match read_dir(
            fd.as_raw_fd(),
            self.al,
            self.threshold,
            collapsed,
            Some(&self.sh.shards),
            sink,
            tk.node,
            bulk_buf,
        ) {
            Ok(d) => d,
            Err(_) => return,
        };
        self.sh
            .shared_unique
            .fetch_add(d.a.new_shared, Ordering::Relaxed);
        self.sh.p_files.fetch_add(d.a.files, Ordering::Relaxed);
        self.sh.p_bytes.fetch_add(d.a.alloc, Ordering::Relaxed);

        let collapse_self = !collapsed
            && (tk.mode == Mode::SelfCollapse
                || (!self.opts.no_collapse && d.markers & M_PYVENV_CFG != 0));
        let children_collapse = !collapsed
            && !collapse_self
            && !self.opts.no_collapse
            && (d.markers & M_CACHEDIR_TAG != 0 || is_children_collapse_name(own.name()));

        if collapsed {
            fold(own, &d.a);
        } else {
            // Big files become nodes, unless this dir folds its subtree.
            let mut a = d.a.clone();
            for b in &d.bigs {
                if collapse_self {
                    a.alloc += b.alloc;
                    a.shared += b.shared;
                    continue;
                }
                let ci = tree.alloc_node();
                let c = tree.node(ci);
                c.set_parent(tk.node);
                c.set_flags(b.flags);
                c.set_name(b.name.clone().into());
                c.set_ino(b.ino);
                c.set_alloc(b.alloc);
                c.set_shared(b.shared);
                c.set_logical(b.logical);
                c.set_mtime(b.mtime);
                c.set_nfiles(1);
            }
            // Collapsed descendants may already be writing into this node, so it accumulates.
            fold(own, &a);
            own.or_markers(d.markers);
            if collapse_self {
                own.or_flags(F_COLLAPSED);
            }
        }

        // Children.
        let mut kids = Vec::new();
        let noff = tk.path.len() + usize::from(!tk.path.is_empty() && !tk.path.ends_with('/'));
        for sd in &d.subs {
            if sd.flags & F_DATALESS != 0 {
                if !collapsed && !collapse_self {
                    let ci = tree.alloc_node();
                    let c = tree.node(ci);
                    c.set_parent(tk.node);
                    c.set_flags(F_DIR | F_DATALESS);
                    c.set_name(sd.name.clone().into());
                    c.set_ino(sd.ino);
                    c.set_mtime(sd.mtime);
                }
                continue;
            }
            let path = join_path(&tk.path, &sd.name);
            if self.opts.skip.iter().any(|s| s == &path) {
                if !collapsed && !collapse_self {
                    let ci = tree.alloc_node();
                    let c = tree.node(ci);
                    c.set_parent(tk.node);
                    c.set_flags(F_DIR | F_DENIED);
                    c.set_name(sd.name.clone().into());
                    c.set_ino(sd.ino);
                }
                self.sh.p_denied.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let mut ct = Task {
                path,
                parent: None,
                name_off: noff,
                node: tk.node,
                dev: tk.dev,
                mode: Mode::Collapsed,
            };
            if !collapsed && !collapse_self {
                let ci = tree.alloc_node();
                let c = tree.node(ci);
                c.set_parent(tk.node);
                c.set_flags(
                    F_DIR | subdir_flags(self.opts.no_collapse, children_collapse, &sd.name),
                );
                c.set_name(sd.name.clone().into());
                c.set_ino(sd.ino);
                ct.node = ci;
                ct.mode = if c.flags() & F_COLLAPSED != 0 {
                    Mode::SelfCollapse
                } else {
                    Mode::Normal
                };
            }
            kids.push(ct);
        }
        if kids.is_empty() {
            return;
        }
        // The open directory is shared by its children, which `openat` relative to it.
        let dr = Arc::new(fd);
        for k in &mut kids {
            k.parent = Some(Arc::clone(&dr));
        }
        push_tasks(self.sh, kids);
    }
}

fn run_workers<'a>(workers: &'a [Worker<'a>], opts: &ScanOptions) {
    std::thread::scope(|s| {
        for w in workers {
            s.spawn(move || {
                if opts.background {
                    sys::set_utility_qos();
                }
                w.run();
            });
        }
    });
}

fn sh_lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().expect("scanner lock")
}

/// Folds what a directory holds into the collapse target.
fn fold(n: &Node, a: &Acc) {
    n.add_alloc(a.alloc);
    n.add_shared(a.shared);
    n.add_logical(a.logical);
    n.add_nfiles(a.files as u32);
    n.add_img_count(a.img_count);
    n.add_img_bytes(a.img_bytes);
    n.add_vid_bytes(a.vid_bytes);
    n.add_aud_bytes(a.aud_bytes);
    n.add_model_bytes(a.model_bytes);
    n.max_mtime(a.mtime);
}

/// Opens a task's directory, relative to its parent when it has one (path-based `open` makes
/// every thread resolve the same ancestors again, and the kernel locks them).
fn open_task_dir(tk: &Task) -> Option<File> {
    let oflags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let mut fd = None;
    if let Some(p) = &tk.parent {
        let name = sys::cs(&tk.path[tk.name_off..])?;
        // SAFETY: a valid path and flags on a descriptor `open` returned.
        let f = unsafe { libc::openat(p.as_raw_fd(), name.as_ptr(), oflags) };
        // Out of descriptors: a plain open may still work.
        fd = (f >= 0).then_some(f);
    }
    let fd = fd.or_else(|| open_path(&tk.path, oflags))?;
    Some(unsafe { File::from_raw_fd(fd) })
}

fn open_path(path: &str, oflags: i32) -> Option<RawFd> {
    let p = sys::cs(path)?;
    // SAFETY: valid strings and flags.
    let fd = unsafe { libc::open(p.as_ptr(), oflags) };
    (fd >= 0).then_some(fd)
}

fn finalize(t: &Tree) {
    let n = t.count();
    for i in 0..n {
        let x = t.node(i);
        x.set_t_alloc(x.alloc());
        x.set_t_shared(x.shared());
        x.set_t_logical(x.logical());
        x.set_t_newest(x.mtime());
        x.set_t_files(x.nfiles() as u64);
        x.set_first_child(NONE);
        x.set_next_sibling(NONE);
    }
    for i in (1..n).rev() {
        let x = t.node(i);
        if x.parent() == NONE {
            continue;
        }
        let p = t.node(x.parent());
        p.add_t_alloc(x.t_alloc());
        p.add_t_shared(x.t_shared());
        p.add_t_logical(x.t_logical());
        p.add_t_files(x.t_files());
        if x.t_newest() > p.t_newest() {
            p.set_t_newest(x.t_newest());
        }
        x.set_next_sibling(p.first_child());
        p.set_first_child(i);
    }
}

fn mix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^= x >> 33;
    x
}

/// Blocking scan. `progress` is called about ten times a second while it runs.
/// `root_flags[i]` may hold `F_COLLAPSED` / `F_PACKAGE` to scan that root folded.
/// Returns None when it was cancelled.
pub fn scan(
    roots: &[String],
    root_flags: Option<&[u32]>,
    options: &ScanOptions,
    cancellation: Option<&Cancellation>,
    progress: &mut Option<Box<dyn FnMut(ScanProgress) + Send>>,
) -> Option<Tree> {
    let threads = if options.threads == 0 {
        sys::default_threads()
    } else {
        options.threads
    };
    let threshold = big_threshold(options);
    let cancel = cancellation.map(|c| Arc::clone(&c.0)).unwrap_or_default();
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let t0 = Instant::now();
    sys::disable_dataless_materialization();
    sys::raise_open_file_limit();

    let mut tree = Tree::new();
    let root = tree.alloc_node();
    let r = tree.node(root);
    r.set_parent(NONE);
    r.set_flags(F_DIR);

    let mut tasks = Vec::with_capacity(roots.len());
    for (i, path) in roots.iter().enumerate() {
        let Ok(st) = std::fs::symlink_metadata(path) else {
            continue;
        };
        if !st.is_dir() {
            continue;
        }
        let ci = tree.alloc_node();
        let c = tree.node(ci);
        c.set_parent(root);
        let mut flags = F_DIR
            | root_flags
                .and_then(|f| f.get(i))
                .map_or(0, |f| f & (F_COLLAPSED | F_PACKAGE));
        let l = trimmed_len(path.as_bytes());
        c.set_name(path[..l].into());
        c.set_ino(st.ino());
        if options.root_device != 0 && st.dev() as u32 != options.root_device {
            flags |= F_MOUNTPOINT;
        }
        c.set_flags(flags);
        if flags & F_MOUNTPOINT != 0 {
            continue;
        }
        tasks.push(Task {
            path: path[..l].to_string(),
            parent: None,
            name_off: 0,
            node: ci,
            dev: st.dev() as u32,
            mode: if flags & F_COLLAPSED != 0 {
                Mode::SelfCollapse
            } else {
                Mode::Normal
            },
        });
    }

    let pending = tasks.len();
    let sh = Arc::new(Shared {
        queue: Mutex::new((tasks, pending)),
        signal: Condvar::new(),
        shards: Shards::new(),
        shared_unique: AtomicU64::new(0),
        p_files: AtomicU64::new(0),
        p_dirs: AtomicU64::new(0),
        p_bytes: AtomicU64::new(0),
        p_denied: AtomicU64::new(0),
        cancel: Arc::clone(&cancel),
    });
    let al = sys::scanner_attrlist(options.want_private);
    let workers: Vec<Worker> = (0..threads)
        .map(|_| Worker {
            sh: &sh,
            tree: &tree,
            al,
            opts: options,
            threshold,
            recs: Mutex::new(Vec::new()),
        })
        .collect();

    // A helper thread reports progress about ten times a second until the scan is over.
    // Condvar + Drop guard guarantees instant wake (0ms tail stall) and panic safety.
    struct MonitorGuard {
        stop: Arc<(Mutex<bool>, Condvar)>,
        handle: Option<std::thread::JoinHandle<()>>,
    }
    impl Drop for MonitorGuard {
        fn drop(&mut self) {
            if let Ok(mut done) = self.stop.0.lock() {
                *done = true;
                self.stop.1.notify_all();
            }
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let monitor = progress.take().map(|mut p| {
        let stop_t = Arc::clone(&stop);
        let sh = Arc::clone(&sh);
        let handle = std::thread::spawn(move || {
            let (lock, cvar) = &*stop_t;
            let mut done = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*done {
                drop(done);
                p(ScanProgress {
                    files: sh.p_files.load(Ordering::Relaxed),
                    dirs: sh.p_dirs.load(Ordering::Relaxed),
                    bytes: sh.p_bytes.load(Ordering::Relaxed),
                    denied: sh.p_denied.load(Ordering::Relaxed),
                });
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                if *guard {
                    break;
                }
                done = cvar
                    .wait_timeout(guard, Duration::from_millis(100))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        });
        MonitorGuard {
            stop,
            handle: Some(handle),
        }
    });
    run_workers(&workers, options);
    drop(monitor);
    let mut recs = Vec::new();
    for w in &workers {
        recs.append(&mut w.recs.lock().expect("recs lock"));
    }
    tree.shared = recs;
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    finalize(&tree);
    tree.set_stats(|s| {
        s.shared_unique = sh.shared_unique.load(Ordering::Relaxed);
        s.denied_dirs = sh.p_denied.load(Ordering::Relaxed);
        s.files = sh.p_files.load(Ordering::Relaxed);
        s.dirs = sh.p_dirs.load(Ordering::Relaxed);
        s.scan_seconds = t0.elapsed().as_secs_f64();
        s.created_at = unix_now();
        s.threads = threads as u32;
    });
    Some(tree)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dump(t: &Tree, i: u32, depth: usize) {
        let n = t.node(i);
        println!(
            "{}{} flags={:x} alloc={} t={} files={}",
            "  ".repeat(depth),
            n.name(),
            n.flags(),
            n.alloc(),
            n.t_alloc(),
            n.t_files()
        );
        let mut c = n.first_child();
        while c != NONE {
            dump(t, c, depth + 1);
            c = t.node(c).next_sibling();
        }
    }

    #[test]
    fn scan_save_load_round_trip() {
        let dir = std::env::temp_dir().join("broom-scan-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("proj/node_modules/x")).expect("create fixture dirs");
        std::fs::write(dir.join("proj/package.json"), "{}").expect("write package.json");
        std::fs::write(dir.join("proj/node_modules/x/big.js"), vec![0u8; 2 << 20])
            .expect("write big.js");
        std::fs::write(dir.join("small.txt"), "hi".repeat(1000)).expect("write small.txt");
        let root = dir.to_str().expect("utf8 path").to_string();
        let t = scan(
            std::slice::from_ref(&root),
            None,
            &ScanOptions::default(),
            None,
            &mut None,
        )
        .expect("scan fixture");
        let rootn = t.node(0).first_child();
        assert_eq!(t.find(root.as_bytes()), Some((rootn, true)));
        let proj = t.find(format!("{root}/proj").as_bytes()).expect("proj").0;
        assert!(t.node(proj).markers() & M_PACKAGE_JSON != 0);
        let nm = t
            .find(format!("{root}/proj/node_modules").as_bytes())
            .expect("node_modules")
            .0;
        assert!(t.node(nm).flags() & F_COLLAPSED != 0);
        assert!(t.node(nm).t_files() >= 1);
        dump(&t, 0, 0);
        let f = dir.join("idx.bin");
        t.save(&f).expect("save index");
        let t2 = Tree::load(&f).expect("load index");
        assert_eq!(t2.count(), t.count());
        // Reachable nodes are stored in pre-order, so indices come back in a new order.
        let nm2 = t2
            .find(format!("{root}/proj/node_modules").as_bytes())
            .expect("node_modules in loaded tree")
            .0;
        assert_eq!(t2.raw_path(nm2), t.raw_path(nm));
        assert_eq!(t2.node(nm2).t_alloc(), t.node(nm).t_alloc());
        assert_eq!(t2.node(nm2).t_files(), t.node(nm).t_files());
        assert_eq!(
            t2.find(format!("{root}/proj/nope").as_bytes()),
            Some((
                t2.find(format!("{root}/proj").as_bytes())
                    .expect("proj in loaded tree")
                    .0,
                false
            ))
        );
    }
}
