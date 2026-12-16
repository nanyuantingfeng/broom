//! Watches the data volume with FSEvents and keeps a scanned tree in step with the disk.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ffi::c_void;
use std::os::unix::fs::MetadataExt;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

use dispatch2::{DispatchQoS, DispatchQueue, DispatchQueueAttr, DispatchRetained};
use objc2_core_foundation::{CFArray, CFString};
use objc2_core_services::{
    ConstFSEventStreamRef, FSEventStreamContext, FSEventStreamCreate, FSEventStreamEventFlags,
    FSEventStreamEventId, FSEventStreamInvalidate, FSEventStreamRef, FSEventStreamRelease,
    FSEventStreamSetDispatchQueue, FSEventStreamStart, FSEventStreamStop,
    FSEventsCopyUUIDForDevice, FSEventsGetCurrentEventId, kFSEventStreamCreateFlagFullHistory,
    kFSEventStreamCreateFlagUseCFTypes, kFSEventStreamCreateFlagWatchRoot,
    kFSEventStreamEventFlagEventIdsWrapped, kFSEventStreamEventFlagHistoryDone,
    kFSEventStreamEventFlagKernelDropped, kFSEventStreamEventFlagMount,
    kFSEventStreamEventFlagMustScanSubDirs, kFSEventStreamEventFlagRootChanged,
    kFSEventStreamEventFlagUnmount, kFSEventStreamEventFlagUserDropped,
    kFSEventStreamEventIdSinceNow,
};

use crate::fastscan::{
    self, F_COLLAPSED, F_DATALESS, F_DETACHED, F_DIR, F_MOUNTPOINT, F_PACKAGE, F_STALE, NONE,
    ScanOptions,
};
use crate::{NodeID, ScanTree, firmlinks, fmt, privacy, sys};

/// Changed directories FSEvents reported, as one batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// Changed directories (data-volume paths) and their FSEvents flags.
    pub paths: HashMap<String, u32>,
    /// The newest event id included.
    pub last_id: u64,
    /// Events were lost or ids were reset: only a full rescan is correct.
    pub rescan_all: Option<String>,
}

impl Batch {
    /// No changed directory and no reason to rescan everything.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.rescan_all.is_none()
    }
}

/// What the stream's callback and the owner thread share, behind one lock.
struct Pending {
    batch: Batch,
    /// True once events from before the start have all been delivered.
    replay_done: bool,
}

/// Heap state the stream's callback points at. It has to outlive the stream: a `DiskWatcher`
/// invalidates and releases its stream before it lets its box go.
struct WatcherState {
    lock: Mutex<Pending>,
    /// Called on a background queue after new events arrive.
    on_events: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl WatcherState {
    fn lock(&self) -> MutexGuard<'_, Pending> {
        self.lock.lock().expect("watcher lock")
    }

    fn receive(
        &self,
        count: usize,
        paths: &CFArray<CFString>,
        flags: &[FSEventStreamEventFlags],
        ids: &[FSEventStreamEventId],
    ) {
        let data_root = firmlinks::DATA_ROOT;
        {
            let mut g = self.lock();
            for i in 0..count {
                let f = flags[i];
                if ids[i] > g.batch.last_id {
                    g.batch.last_id = ids[i];
                }
                if f & kFSEventStreamEventFlagHistoryDone != 0 {
                    g.replay_done = true;
                    continue;
                }
                if f & kFSEventStreamEventFlagEventIdsWrapped != 0 {
                    g.batch.rescan_all = Some("event ids wrapped".into());
                    continue;
                }
                if f & kFSEventStreamEventFlagRootChanged != 0 {
                    g.batch.rescan_all = Some("watched root changed".into());
                    continue;
                }
                if f & (kFSEventStreamEventFlagUserDropped | kFSEventStreamEventFlagKernelDropped)
                    != 0
                {
                    g.batch.rescan_all = Some("events were dropped".into());
                    continue;
                }
                if f & (kFSEventStreamEventFlagMount | kFSEventStreamEventFlagUnmount) != 0 {
                    continue;
                }
                let Some(p) = paths.get(i) else { continue };
                let mut p = p.to_string();
                while p.len() > 1 && p.ends_with('/') {
                    p.pop();
                }
                let p = firmlinks::data_path(&p);
                if p != data_root
                    && !(p.starts_with(data_root)
                        && p.as_bytes().get(data_root.len()) == Some(&b'/'))
                {
                    continue;
                }
                *g.batch.paths.entry(p).or_insert(0) |= f;
            }
        }
        // Held while it runs: the closure must not call `set_on_events`.
        if let Some(f) = self.on_events.lock().expect("on_events lock").as_ref() {
            f();
        }
    }
}

unsafe extern "C-unwind" fn retain_state(info: *const c_void) -> *const c_void {
    if !info.is_null() {
        // SAFETY: `info` was created from `Arc::as_ptr` on a live `Arc<WatcherState>`.
        unsafe { Arc::increment_strong_count(info.cast::<WatcherState>()) };
    }
    info
}

unsafe extern "C-unwind" fn release_state(info: *const c_void) {
    if !info.is_null() {
        // SAFETY: balances the `retain_state` increment performed by FSEvents.
        unsafe { Arc::decrement_strong_count(info.cast::<WatcherState>()) };
    }
}

unsafe extern "C-unwind" fn stream_callback(
    _stream: ConstFSEventStreamRef,
    info: *mut c_void,
    count: usize,
    paths: NonNull<c_void>,
    flags: NonNull<FSEventStreamEventFlags>,
    ids: NonNull<FSEventStreamEventId>,
) {
    if info.is_null() {
        return;
    }
    // SAFETY: `info` is retained by the FSEventStream via `retain_state`/`release_state` for
    // the entire lifetime of the stream and any in-flight callback on the dispatch queue.
    //
    // FSEvents passes `count` flags and ids, and with kFSEventStreamCreateFlagUseCFTypes a
    // CFArray of CFStrings; all of them stay valid for the duration of the callback.
    unsafe {
        let state = &*info.cast::<WatcherState>();
        let list = paths.cast::<CFArray<CFString>>().as_ref();
        let flags = std::slice::from_raw_parts(flags.as_ptr(), count);
        let ids = std::slice::from_raw_parts(ids.as_ptr(), count);
        state.receive(count, list, flags, ids);
    }
}

/// Watches the data volume with FSEvents and collects the directories that changed.
///
/// FSEvents reports directories (not files), with user-visible paths
/// (/Users/...); they are mapped back to data-volume paths here.
pub struct DiskWatcher {
    state: Arc<WatcherState>,
    stream: Option<FSEventStreamRef>,
    queue: DispatchRetained<DispatchQueue>,
    since: u64,
}

// SAFETY: the Swift class is `@unchecked Sendable` for the same reason: the stream pointer is
// only touched by `start` and `stop`, which need exclusive access, and everything the callback
// shares with them is behind a lock.
unsafe impl Send for DiskWatcher {}
unsafe impl Sync for DiskWatcher {}

impl DiskWatcher {
    /// Starts from `since` (events after it are replayed first), or from now if 0.
    pub fn new(since: u64) -> DiskWatcher {
        let attr =
            DispatchQueueAttr::with_qos_class(DispatchQueueAttr::SERIAL, DispatchQoS::Utility, 0);
        DiskWatcher {
            state: Arc::new(WatcherState {
                lock: Mutex::new(Pending {
                    batch: Batch {
                        last_id: since,
                        ..Default::default()
                    },
                    replay_done: false,
                }),
                on_events: Mutex::new(None),
            }),
            stream: None,
            queue: DispatchQueue::new("Broom.fsevents", Some(&attr)),
            since,
        }
    }

    /// Called on a background queue after new events arrive.
    ///
    /// It runs while the watcher holds its lock on it, so it must not call `set_on_events`.
    pub fn set_on_events(&self, f: Box<dyn Fn() + Send>) {
        *self.state.on_events.lock().expect("on_events lock") = Some(f);
    }

    /// The FSEvents id right now: where a fresh full scan starts.
    pub fn current_event_id() -> u64 {
        // SAFETY: no arguments and no preconditions.
        unsafe { FSEventsGetCurrentEventId() }
    }

    /// The device the data volume is on (0 when it cannot be stat'ed); listings must stay on it.
    pub fn data_device() -> u32 {
        std::fs::metadata(firmlinks::DATA_ROOT).map_or(0, |st| st.dev() as u32)
    }

    /// Identifies the FSEvents database of the data volume; event ids are only valid with the same UUID.
    pub fn database_uuid() -> Option<[u8; 16]> {
        let dev = std::fs::metadata(firmlinks::DATA_ROOT).ok()?.dev() as u32 as libc::dev_t;
        // SAFETY: plain query of the FSEvents database of a device.
        let u = unsafe { FSEventsCopyUUIDForDevice(dev) }?;
        let b = u.uuid_bytes();
        Some([
            b.byte0, b.byte1, b.byte2, b.byte3, b.byte4, b.byte5, b.byte6, b.byte7, b.byte8,
            b.byte9, b.byte10, b.byte11, b.byte12, b.byte13, b.byte14, b.byte15,
        ])
    }

    /// True once events from before the start have all been delivered.
    pub fn caught_up(&self) -> bool {
        self.state.lock().replay_done
    }

    /// Starts the stream. False when FSEvents could not start it.
    pub fn start(&mut self) -> bool {
        if self.stream.is_some() {
            return true;
        }
        let root = CFString::from_str(firmlinks::DATA_ROOT);
        let mut ctx = FSEventStreamContext {
            version: 0,
            info: Arc::as_ptr(&self.state) as *mut c_void,
            retain: Some(retain_state),
            release: Some(release_state),
            copyDescription: None,
        };
        let flags = kFSEventStreamCreateFlagUseCFTypes
            | kFSEventStreamCreateFlagWatchRoot
            | kFSEventStreamCreateFlagFullHistory;
        let from = if self.since == 0 {
            kFSEventStreamEventIdSinceNow
        } else {
            self.since
        };
        let watch = CFArray::<CFString>::from_retained_objects(&[root]);
        // SAFETY: `ctx` is a valid context whose `info` outlives the stream (the watcher stops the
        // stream before its state goes), `watch` holds the one path to watch, and the callback
        // has the shape FSEvents calls.
        let s = unsafe {
            FSEventStreamCreate(
                None,
                Some(stream_callback),
                &mut ctx,
                watch.as_opaque(),
                from,
                1.0,
                flags,
            )
        };
        if s.is_null() {
            return false;
        }
        if self.since == 0 {
            self.state.lock().replay_done = true;
        }
        // SAFETY: `s` is the stream `FSEventStreamCreate` returned and nobody has scheduled it
        // yet; the queue outlives it.
        unsafe { FSEventStreamSetDispatchQueue(s, Some(&self.queue)) };
        // SAFETY: `s` is a valid, scheduled stream.
        if !unsafe { FSEventStreamStart(s) } {
            // SAFETY: a stream that did not start must still be invalidated before it is released.
            unsafe {
                FSEventStreamInvalidate(s);
                FSEventStreamRelease(s);
            }
            return false;
        }
        self.stream = Some(s);
        true
    }

    /// Stops the stream. Afterwards no callback is running, and none will be delivered, so the
    /// state it points at may go.
    pub fn stop(&mut self) {
        let Some(s) = self.stream.take() else { return };
        // SAFETY: `s` is the stream that `start` kept, and it has not been invalidated or
        // released before.
        unsafe {
            FSEventStreamStop(s);
            FSEventStreamInvalidate(s);
            FSEventStreamRelease(s);
        }
    }

    /// Takes everything collected so far.
    pub fn drain(&self) -> Batch {
        let mut g = self.state.lock();
        let b = std::mem::take(&mut g.batch);
        g.batch.last_id = b.last_id;
        b
    }

    /// Puts paths back that were not handled yet.
    pub fn requeue(&self, paths: &HashMap<String, u32>) {
        if paths.is_empty() {
            return;
        }
        let mut g = self.state.lock();
        for (p, f) in paths {
            *g.batch.paths.entry(p.clone()).or_insert(0) |= f;
        }
    }

    /// Directories collected and not drained yet.
    pub fn pending_count(&self) -> usize {
        self.state.lock().batch.paths.len()
    }
}

impl Drop for DiskWatcher {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Keeps a `ScanTree` in step with the disk: FSEvents batches become one-level
/// directory rescans, rescans of folded subtrees, and scans of new folders.
///
/// Each update has three steps so the tree is never read while it is changed:
/// `prepare` reads the tree, `perform` only touches the disk, `apply` changes the tree.
///
/// Work that is put off (a big folded subtree such as a Photos library, or a
/// busy folder relisted moments ago) marks its node F_STALE. The flag is
/// saved with the index, so the event id can move on without losing it.
pub struct LiveIndex {
    pub watcher: DiskWatcher,
    pub device: u32,
    pub events_uuid: Option<[u8; 16]>,
    /// Folded subtrees (node_modules, .git, ...) are rescanned at most this often.
    pub folded_cooldown: f64,
    /// A folder is relisted at most this often: the first change shows at once, a folder
    /// that apps rewrite every second (caches, logs) costs a fraction.
    pub dir_cooldown: f64,
    /// Folders with more entries than this are relisted at most this often.
    pub large_dir_cooldown: f64,
    pub large_dir_entries: usize,
    /// Work that reads more files than this is "big" (a Photos library, a browser cache
    /// with 100k entries): never done during a catch-up, and in the app at most every
    /// `files / 250` seconds, so it costs about 1% of one core.
    pub big_files: u64,
    /// Folders never read (see `privacy`); set from `privacy::roots_to_skip`.
    pub skip: Vec<String>,

    last_refresh: HashMap<NodeID, f64>,
    /// Seconds the last read of a folder took, when it was slow.
    slowness: HashMap<NodeID, f64>,
    /// Ordered by node, so that the same batch always yields the same plan.
    stale: BTreeSet<NodeID>,
    adopted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Running in the app: cooldowns spread the cost of busy and big folders over time.
    Live,
    /// One-shot catch-up (command line): everything except big folded subtrees, now.
    CatchUp,
}

/// A subdirectory as the tree knew it when the update was planned.
struct Child {
    ino: u64,
    is_dir: bool,
}

enum Work {
    Listing {
        node: NodeID,
        path: String,
        ino: u64,
        folded: u32,
        depth: usize,
        children: HashMap<String, Child>,
    },
    Rescan {
        node: NodeID,
        path: String,
        flags: u32,
        depth: usize,
    },
}

impl Work {
    fn node(&self) -> NodeID {
        match self {
            Work::Listing { node, .. } | Work::Rescan { node, .. } => *node,
        }
    }
}

/// What an update will read (step 1).
#[derive(Default)]
pub struct Plan {
    work: Vec<Work>,
    /// Put off until later: marked stale.
    deferred: Vec<NodeID>,
    pub rescan_all: Option<String>,
    pub last_id: u64,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.work.is_empty() && self.deferred.is_empty() && self.rescan_all.is_none()
    }

    pub fn count(&self) -> usize {
        self.work.len()
    }

    /// Put off until later: the outcome hands them to `apply`, which marks them stale.
    pub fn deferred(&self) -> &[NodeID] {
        &self.deferred
    }

    /// What will be read: (path, whole subtree?) — for diagnostics.
    pub fn targets(&self) -> Vec<(String, bool)> {
        self.work
            .iter()
            .map(|w| match w {
                Work::Listing { path, .. } => (path.clone(), false),
                Work::Rescan { path, .. } => (path.clone(), true),
            })
            .collect()
    }
}

// step 2: read the disk (no tree access)

/// One directory level as it is on disk now, and how reading it went.
#[derive(Default)]
struct Listing {
    raw: fastscan::Listing,
    /// errno of the listing: 0 when it was read.
    code: i32,
    seconds: f64,
}

enum Result {
    Listing {
        node: NodeID,
        depth: usize,
        listing: Listing,
        sources: Option<Vec<u32>>,
    },
    Replace {
        node: NodeID,
        depth: usize,
        source: Option<u32>,
    },
    Gone {
        node: NodeID,
        depth: usize,
    },
}

impl Result {
    fn depth(&self) -> usize {
        match self {
            Result::Listing { depth, .. }
            | Result::Replace { depth, .. }
            | Result::Gone { depth, .. } => *depth,
        }
    }
}

/// What step 2 read. Step 3 applies it to the tree.
pub struct Outcome {
    results: Vec<Result>,
    handled: Vec<NodeID>,
    deferred: Vec<NodeID>,
    src: Option<ScanTree>,
    pub last_id: u64,
    pub listed: usize,
    pub scanned_roots: usize,
    /// The subtree scan could not run; nothing was applied and a full rescan is needed.
    pub failed: bool,
    /// Folders that took over a second to read (diagnostics).
    pub slow: Vec<(String, f64)>,
}

impl Outcome {
    /// Put off until later: `apply` marks these stale.
    pub fn deferred(&self) -> &[NodeID] {
        &self.deferred
    }
}

/// What an update changed in the tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub changed: usize,
    /// Change in the scanned total, in bytes (signed).
    pub delta: i64,
}

pub enum CatchUp {
    Current { changed: usize },
    NeedsRescan(String),
}

impl LiveIndex {
    pub fn new(since: u64) -> LiveIndex {
        LiveIndex {
            watcher: DiskWatcher::new(since),
            device: DiskWatcher::data_device(),
            events_uuid: DiskWatcher::database_uuid(),
            folded_cooldown: 60.0,
            dir_cooldown: 5.0,
            large_dir_cooldown: 20.0,
            large_dir_entries: 5_000,
            big_files: 20_000,
            skip: Vec::new(),
            last_refresh: HashMap::new(),
            slowness: HashMap::new(),
            stale: BTreeSet::new(),
            adopted: false,
        }
    }

    /// Whether `tree` can be caught up from FSEvents rather than rescanned.
    pub fn can_resume(tree: &ScanTree) -> bool {
        tree.event_id() != 0
            && tree
                .events_uuid()
                .is_some_and(|u| Some(u) == DiskWatcher::database_uuid())
    }

    /// Nodes waiting for a deferred refresh.
    pub fn stale_count(&self) -> usize {
        self.stale.len()
    }

    fn big_cooldown(&self, files: u64, base: f64) -> f64 {
        3600.0f64.min(base.max(files as f64 / 250.0))
    }

    // MARK: step 1: plan (reads the tree)

    /// Drains the watcher and decides what to rescan now and what to put off.
    pub fn prepare(&mut self, tree: &ScanTree, mode: Mode, now: f64) -> Plan {
        if !self.adopted {
            self.adopted = true;
            for i in 1..tree.count() as NodeID {
                if tree.node(i).flags() & (F_STALE | F_DETACHED) == F_STALE {
                    self.stale.insert(i);
                }
            }
        }
        let batch = self.watcher.drain();
        let mut plan = Plan {
            last_id: batch.last_id,
            ..Default::default()
        };
        if let Some(r) = batch.rescan_all {
            plan.rescan_all = Some(r);
            return plan;
        }
        if batch.paths.len() > 400_000 {
            plan.rescan_all = Some(format!("too many changes ({})", batch.paths.len()));
            return plan;
        }

        let must_scan_sub = kFSEventStreamEventFlagMustScanSubDirs;
        // node → (subtree rescan?, required by FSEvents?)
        let mut targets: BTreeMap<NodeID, (bool, bool)> = BTreeMap::new();
        for (path, flags) in &batch.paths {
            if !self.skip.is_empty() && privacy::is_inside(path, &self.skip) {
                continue;
            }
            let Some((n, _)) = tree.nearest(path) else {
                continue;
            };
            let x = tree.node(n);
            let mut target = n;
            let forced = flags & must_scan_sub != 0;
            let mut subtree = forced;
            if x.flags() & F_MOUNTPOINT != 0 {
                continue;
            }
            if x.flags() & F_COLLAPSED != 0 {
                subtree = true;
            } else if x.flags() & F_DIR == 0 {
                let Some(p) = tree.parent(n) else { continue };
                target = p;
            }
            if subtree && (tree.parent(target) == Some(ScanTree::ROOT) || target == ScanTree::ROOT)
            {
                plan.rescan_all = Some("the whole volume needs a rescan".into());
                return plan;
            }
            let have = targets.get(&target).copied();
            targets.insert(
                target,
                (
                    have.is_some_and(|h| h.0) || subtree,
                    have.is_some_and(|h| h.1) || forced,
                ),
            );
        }
        for &s in &self.stale {
            if !targets.contains_key(&s) && !tree.is_detached(s) {
                targets.insert(s, (tree.node(s).flags() & F_COLLAPSED != 0, false));
            }
        }

        // Now, or later?
        // node → whole subtree?
        let mut due: BTreeMap<NodeID, bool> = BTreeMap::new();
        for (&node, &t) in &targets {
            let x = tree.node(node);
            let whole = t.0 || x.flags() & F_COLLAPSED != 0;
            let cost = if whole {
                x.t_files()
            } else {
                x.nfiles() as u64
            };
            let mut base = if whole {
                self.folded_cooldown
            } else if x.nfiles() as usize > self.large_dir_entries {
                self.large_dir_cooldown
            } else {
                self.dir_cooldown
            };
            // A folder that took seconds to read waits a hundred times as long before the next read.
            if let Some(&slow) = self.slowness.get(&node) {
                base = 3600.0f64.min(base.max(slow * 100.0));
            }
            let mut later = false;
            if t.1 {
                later = false;
            } else if cost > self.big_files {
                if mode == Mode::CatchUp {
                    later = true;
                } else if let Some(&last) = self.last_refresh.get(&node) {
                    later = now - last < self.big_cooldown(cost, base);
                } else {
                    self.last_refresh.insert(node, now); // start the clock; first refresh after one cooldown
                    later = true;
                }
            } else if mode == Mode::Live
                && let Some(&last) = self.last_refresh.get(&node)
            {
                later = now - last < base;
            }
            if later {
                if !self.stale.contains(&node) {
                    plan.deferred.push(node);
                }
            } else {
                due.insert(node, t.0);
            }
        }

        // A subtree rescan covers everything below it.
        let subtree_nodes: BTreeSet<NodeID> =
            due.iter().filter(|(_, s)| **s).map(|(&n, _)| n).collect();
        for (&node, &subtree) in &due {
            let mut covered = false;
            let mut cur = tree.parent(node);
            while let Some(c) = cur {
                if c == ScanTree::ROOT {
                    break;
                }
                if subtree_nodes.contains(&c) {
                    covered = true;
                    break;
                }
                cur = tree.parent(c);
            }
            if covered {
                self.stale.remove(&node);
                continue;
            }
            let x = tree.node(node);
            let depth = tree.depth(node);
            let path = tree.raw_path(node);
            if !self.skip.is_empty() && privacy::is_inside(&path, &self.skip) {
                self.stale.remove(&node);
                continue;
            }
            let fold_flags = x.flags() & (F_COLLAPSED | F_PACKAGE);
            if subtree {
                plan.work.push(Work::Rescan {
                    node,
                    path,
                    flags: fold_flags,
                    depth,
                });
            } else {
                let mut kids = HashMap::new();
                let mut c = x.first_child();
                while c != NONE {
                    let y = tree.node(c);
                    if y.flags() & F_DIR != 0 {
                        kids.insert(
                            tree.name(c).to_string(),
                            Child {
                                ino: y.ino(),
                                is_dir: true,
                            },
                        );
                    }
                    c = y.next_sibling();
                }
                plan.work.push(Work::Listing {
                    node,
                    path,
                    ino: x.ino(),
                    folded: fold_flags,
                    depth,
                    children: kids,
                });
            }
        }
        plan
    }

    // MARK: step 2: read the disk (no tree access)

    pub fn perform(&self, plan: &Plan) -> Outcome {
        let work = &plan.work;
        let dev = self.device;
        let mut out = Outcome {
            results: Vec::new(),
            handled: work.iter().map(Work::node).collect(),
            deferred: plan.deferred.clone(),
            src: None,
            last_id: plan.last_id,
            listed: work.len(),
            scanned_roots: 0,
            failed: false,
            slow: Vec::new(),
        };

        // One-level listings: run inline for tiny batches to avoid spawning a thread pool.
        let opts = ScanOptions::default();
        let mut listings: Vec<Listing> = (0..work.len()).map(|_| Listing::default()).collect();
        let list_one = |path: &str, buf: &mut [u8]| {
            let t0 = Instant::now();
            // The listing stays zeroed on error, and reports the errno.
            let (code, raw) = match fastscan::list_dir_with_buf(path, dev, &opts, buf) {
                Ok(l) => (0, l),
                Err(e) => (
                    e.raw_os_error().unwrap_or(libc::EIO),
                    fastscan::Listing::default(),
                ),
            };
            Listing {
                raw,
                code,
                seconds: t0.elapsed().as_secs_f64(),
            }
        };
        if work.len() <= 2 {
            let mut buf = vec![0u8; sys::BULK_BUF];
            for (i, w) in work.iter().enumerate() {
                if let Work::Listing { path, .. } = w {
                    listings[i] = list_one(path, &mut buf);
                }
            }
        } else {
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                let workers: Vec<_> = (0..work.len().min(sys::default_threads()))
                    .map(|_| {
                        s.spawn(|| {
                            let mut buf = vec![0u8; sys::BULK_BUF];
                            let mut mine = Vec::new();
                            loop {
                                let i = next.fetch_add(1, Ordering::Relaxed);
                                if i >= work.len() {
                                    break;
                                }
                                let Work::Listing { path, .. } = &work[i] else {
                                    continue;
                                };
                                mine.push((i, list_one(path, &mut buf)));
                            }
                            mine
                        })
                    })
                    .collect();
                for w in workers {
                    for (i, l) in w.join().expect("a listing thread panicked") {
                        listings[i] = l;
                    }
                }
            });
        }

        // Everything that needs a full subtree scan, scanned in one run.
        let mut roots: Vec<String> = Vec::new();
        let mut root_flags: Vec<u32> = Vec::new();
        let mut root_index: HashMap<String, usize> = HashMap::new();
        let mut add_root = |path: &str, flags: u32| {
            if !root_index.contains_key(path) {
                root_index.insert(path.to_string(), roots.len());
                roots.push(path.to_string());
                root_flags.push(flags);
            }
        };
        /// What step 3 will do, in the order the work was planned.
        enum Pending {
            Listing(NodeID, usize, Listing, Vec<Option<String>>),
            Replace(NodeID, usize, String),
            Gone(NodeID, usize),
        }
        let mut pending: Vec<Pending> = Vec::new();
        for (i, w) in work.iter().enumerate() {
            match w {
                Work::Rescan {
                    node,
                    path,
                    flags,
                    depth,
                } => {
                    add_root(path, *flags);
                    pending.push(Pending::Replace(*node, *depth, path.clone()));
                }
                Work::Listing {
                    node,
                    path,
                    ino,
                    folded,
                    depth,
                    children: kids,
                } => {
                    let l = &mut listings[i];
                    if l.seconds > 1.0 {
                        out.slow.push((path.clone(), l.seconds));
                    }
                    let rc = l.code;
                    if rc == libc::ENOENT || rc == libc::ENOTDIR || rc == libc::ELOOP {
                        pending.push(Pending::Gone(*node, *depth));
                        continue;
                    }
                    if rc != 0 {
                        continue; // denied, another device, ...
                    }
                    if l.raw.ino != *ino || l.raw.collapse_self {
                        // Replaced by another folder, or it turned out to be a venv: rescan it whole.
                        add_root(
                            path,
                            if l.raw.collapse_self {
                                F_COLLAPSED | *folded
                            } else {
                                *folded
                            },
                        );
                        pending.push(Pending::Replace(*node, *depth, path.clone()));
                        continue;
                    }
                    let mut sub_roots: Vec<Option<String>> = Vec::new();
                    for e in &l.raw.subs {
                        if e.flags & F_DATALESS != 0 {
                            sub_roots.push(None);
                            continue;
                        }
                        if let Some(old) = kids.get(&e.name)
                            && old.is_dir
                            && old.ino == e.ino
                        {
                            sub_roots.push(None);
                            continue;
                        }
                        let p = if path == "/" {
                            format!("/{}", e.name)
                        } else {
                            format!("{path}/{}", e.name)
                        };
                        if !self.skip.is_empty() && privacy::is_inside(&p, &self.skip) {
                            sub_roots.push(None);
                            continue;
                        }
                        add_root(&p, e.flags & (F_COLLAPSED | F_PACKAGE));
                        sub_roots.push(Some(p));
                    }
                    pending.push(Pending::Listing(
                        *node,
                        *depth,
                        std::mem::take(l),
                        sub_roots,
                    ));
                }
            }
        }

        let mut src_node: HashMap<String, u32> = HashMap::new();
        if !roots.is_empty() {
            let o = ScanOptions {
                threads: roots.len().clamp(2, 4),
                background: true,
                root_device: dev,
                skip: self.skip.clone(),
                ..ScanOptions::default()
            };
            let Some(src) = ScanTree::scan(&roots, Some(&root_flags), &o, None, None) else {
                out.failed = true;
                return out;
            };
            for r in src.children(ScanTree::ROOT) {
                src_node.insert(src.name(r).to_string(), r);
            }
            out.src = Some(src);
            out.scanned_roots = roots.len();
        }
        for p in pending {
            match p {
                Pending::Listing(node, depth, l, sub_roots) => {
                    let sources = sub_roots.iter().any(Option::is_some).then(|| {
                        sub_roots
                            .iter()
                            .map(|r| {
                                r.as_ref()
                                    .and_then(|r| src_node.get(r))
                                    .copied()
                                    .unwrap_or(NONE)
                            })
                            .collect()
                    });
                    out.results.push(Result::Listing {
                        node,
                        depth,
                        listing: l,
                        sources,
                    });
                }
                Pending::Replace(node, depth, path) => {
                    out.results.push(Result::Replace {
                        node,
                        depth,
                        source: src_node.get(&path).copied(),
                    });
                }
                Pending::Gone(node, depth) => out.results.push(Result::Gone { node, depth }),
            }
        }
        out
    }

    // MARK: step 3: change the tree

    pub fn apply(&mut self, tree: &ScanTree, out: &Outcome, now: f64) -> Summary {
        let mut s = Summary::default();
        let before = tree.size(ScanTree::ROOT);
        let mut results: Vec<&Result> = out.results.iter().collect();
        results.sort_by_key(|r| r.depth());
        for r in results {
            match r {
                Result::Listing {
                    node,
                    listing: l,
                    sources,
                    ..
                } => {
                    let node = *node;
                    if tree.is_detached(node) {
                        continue;
                    }
                    let src = sources
                        .as_ref()
                        .and_then(|s| out.src.as_ref().map(|t| (&t.raw, s.as_slice())));
                    tree.raw.apply_listing(node, &l.raw, src);
                    self.last_refresh.insert(node, now);
                    if l.seconds > 0.5 {
                        self.slowness.insert(node, l.seconds);
                    } else {
                        self.slowness.remove(&node);
                    }
                    s.changed += 1;
                }
                Result::Replace { node, source, .. } => {
                    let node = *node;
                    if tree.is_detached(node) || tree.parent(node) == Some(ScanTree::ROOT) {
                        continue;
                    }
                    match (source, &out.src) {
                        (Some(source), Some(src)) => {
                            tree.raw.replace(node, &src.raw, *source);
                            if tree.node(node).flags() & F_COLLAPSED != 0 {
                                self.last_refresh.insert(node, now);
                            }
                        }
                        _ => tree.raw.remove(node),
                    }
                    s.changed += 1;
                }
                Result::Gone { node, .. } => {
                    let node = *node;
                    if tree.is_detached(node) || tree.parent(node) == Some(ScanTree::ROOT) {
                        continue;
                    }
                    tree.raw.remove(node);
                    s.changed += 1;
                }
            }
        }
        for n in &out.handled {
            if !tree.is_detached(*n) {
                let x = tree.node(*n);
                x.set_flags(x.flags() & !F_STALE);
            }
        }
        for n in &out.handled {
            self.stale.remove(n);
        }
        for n in &out.deferred {
            if !tree.is_detached(*n) {
                tree.node(*n).or_flags(F_STALE);
                self.stale.insert(*n);
            }
        }
        if self.stale.len() > 1000 {
            self.stale.retain(|&n| !tree.is_detached(n));
        }
        if out.last_id > tree.event_id() {
            tree.set_events(out.last_id, self.events_uuid);
        }
        tree.touch();
        s.delta = tree.size(ScanTree::ROOT).wrapping_sub(before) as i64;
        if self.slowness.len() > 200 {
            self.slowness.retain(|&n, _| !tree.is_detached(n));
        }
        if self.last_refresh.len() > 5_000 {
            // Short cooldowns are long over after a minute; big work keeps its clock for up to an hour.
            let big_files = self.big_files;
            self.last_refresh.retain(|&node, t| {
                if tree.is_detached(node) {
                    return false;
                }
                let age = now - *t;
                let x = tree.node(node);
                age < 60.0
                    || ((x.t_files() > big_files || x.nfiles() as u64 > big_files) && age < 3600.0)
            });
        }
        s
    }

    /// Resets cached per-node metadata after `ScanTree::compact()` renumbers every `NodeID`.
    /// Existing `F_STALE` flags on the compacted tree are re-adopted on the next `prepare`.
    pub fn reset_after_compact(&mut self) {
        self.last_refresh.clear();
        self.slowness.clear();
        self.stale.clear();
        self.adopted = false;
    }

    /// Records where a fresh full scan starts, so events during the scan are replayed afterwards.
    pub fn stamp(tree: &ScanTree, started_at: u64) {
        tree.set_events(started_at, DiskWatcher::database_uuid());
    }

    // MARK: catching up (command line)

    /// Replays the events since the tree was saved and applies them, synchronously.
    pub fn catch_up(tree: &ScanTree, timeout: f64) -> CatchUp {
        if !Self::can_resume(tree) {
            return CatchUp::NeedsRescan("the index has no usable event history".into());
        }
        let mut live = LiveIndex::new(tree.event_id());
        live.skip = privacy::roots_to_skip();
        if !live.watcher.start() {
            return CatchUp::NeedsRescan("FSEvents could not start".into());
        }
        let deadline = fmt::now() + timeout;
        while !live.watcher.caught_up() {
            if fmt::now() > deadline {
                live.watcher.stop();
                return CatchUp::NeedsRescan("replaying events took too long".into());
            }
            std::thread::sleep(std::time::Duration::from_secs_f64(0.05));
        }
        live.watcher.stop();
        let mut changed = 0;
        loop {
            let plan = live.prepare(tree, Mode::CatchUp, fmt::now());
            if let Some(r) = plan.rescan_all {
                return CatchUp::NeedsRescan(r);
            }
            if plan.is_empty() {
                if plan.last_id > tree.event_id() {
                    tree.set_events(plan.last_id, live.events_uuid);
                }
                tree.touch();
                break;
            }
            let out = live.perform(&plan);
            if out.failed {
                return CatchUp::NeedsRescan("a folder scan failed".into());
            }
            changed += live.apply(tree, &out, fmt::now()).changed;
        }
        CatchUp::Current { changed }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use super::*;
    use crate::fastscan::F_DENIED;
    use crate::paths;

    /// A scratch folder on the data volume (APFS, so clones work).
    struct Fixture {
        /// The whole scratch tree; removed on drop.
        base: PathBuf,
        root: String,
    }

    static FIXTURES: AtomicU32 = AtomicU32::new(0);

    impl Fixture {
        fn new(name: &str) -> std::io::Result<Fixture> {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let unique = format!(
                "{:x}{:x}{:x}",
                std::process::id(),
                nanos,
                FIXTURES.fetch_add(1, Ordering::Relaxed)
            );
            let base = std::env::temp_dir().join("smd-tests").join(unique);
            let root = base.join(
                name.chars()
                    .filter(|c| c.is_alphanumeric())
                    .collect::<String>(),
            );
            std::fs::create_dir_all(&root)?;
            Ok(Fixture {
                base,
                root: root.to_string_lossy().into_owned(),
            })
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.base);
        }
    }

    /// `mb` MiB with one random byte in every 4 KiB block, so the file really occupies its size.
    fn speckled(mb: usize) -> Vec<u8> {
        let mut bytes = vec![0u8; mb.max(1) << 20];
        let mut x = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(1, |d| d.as_nanos() as u64)
            | 1;
        let (blocks, _) = bytes.as_chunks_mut::<4096>();
        for b in blocks {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            b[0] = x as u8 | 1;
        }
        bytes
    }

    /// Every reachable node by path (relative to the scan root) with all its values.
    fn signature(t: &ScanTree) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let root = t.children(ScanTree::ROOT)[0];
        let root_path = t.raw_path(root);
        t.walk(root, |i| {
            let n = t.node(i);
            let rel = t.raw_path(i)[root_path.len()..].to_string();
            out.insert(
                if rel.is_empty() { "/".to_string() } else { rel },
                format!(
                    "f={} m={} own={}/{}/{}/{} img={}/{} av=/{}/{}/{} t={}/{}/{}/{} mt={} new={} ino={}",
                    n.flags(),
                    n.markers(),
                    n.alloc(),
                    n.shared(),
                    n.logical(),
                    n.nfiles(),
                    n.img_count(),
                    n.img_bytes(),
                    n.vid_bytes(),
                    n.aud_bytes(),
                    n.model_bytes(),
                    n.t_alloc(),
                    n.t_shared(),
                    n.t_logical(),
                    n.t_files(),
                    n.mtime(),
                    n.t_newest(),
                    n.ino()
                ),
            );
            true
        });
        out
    }

    fn expect_same(a: &ScanTree, b: &ScanTree) {
        let (sa, sb) = (signature(a), signature(b));
        let keys: BTreeSet<String> = sa.keys().chain(sb.keys()).cloned().collect();
        let mut issues = Vec::new();
        for k in &keys {
            let (x, y) = (sa.get(k), sb.get(k));
            if x != y {
                issues.push(format!(
                    "{k}\n  live:  {}\n  fresh: {}",
                    x.map_or("missing", String::as_str),
                    y.map_or("missing", String::as_str)
                ));
            }
        }
        assert!(issues.is_empty(), "{}", issues.join("\n"));
        assert_eq!(a.size(ScanTree::ROOT), b.size(ScanTree::ROOT));
    }

    /// The fixture root as the data-volume path FSEvents reports (/System/Volumes/Data/private/var/...).
    fn data_root(f: &Fixture) -> String {
        // Not the standardized spelling: only the real path counts, and nothing may strip /private again.
        std::fs::canonicalize(&f.root).map_or_else(
            |_| f.root.clone(),
            |real| firmlinks::data_path(&real.to_string_lossy()),
        )
    }

    fn scan(root: &str) -> ScanTree {
        ScanTree::scan(
            &[root.to_string()],
            None,
            &ScanOptions::default(),
            None,
            None,
        )
        .expect("the scan was not cancelled")
    }

    fn update(tree: &ScanTree, live: &mut LiveIndex, root: &str, rels: &[&str]) -> Summary {
        let paths: HashMap<String, u32> = rels
            .iter()
            .map(|r| {
                (
                    format!(
                        "{root}{}",
                        if r.is_empty() {
                            String::new()
                        } else {
                            format!("/{r}")
                        }
                    ),
                    0,
                )
            })
            .collect();
        live.watcher.requeue(&paths);
        let plan = live.prepare(tree, Mode::CatchUp, fmt::now());
        assert!(plan.rescan_all.is_none());
        let out = live.perform(&plan);
        assert!(!out.failed);
        live.apply(tree, &out, fmt::now())
    }

    fn write(root: &str, rel: &str, mb: usize, text: &str) -> std::io::Result<()> {
        let path = format!("{root}/{rel}");
        std::fs::create_dir_all(paths::deleting_last(&path))?;
        if mb > 0 {
            std::fs::write(&path, speckled(mb))
        } else {
            std::fs::write(&path, text)
        }
    }

    #[test]
    fn patched_tree_matches_a_fresh_scan() -> std::io::Result<()> {
        let f = Fixture::new("patchedTreeMatchesAFreshScan")?;
        let r = data_root(&f);
        write(&r, "a/small.txt", 0, "x")?;
        write(&r, "a/big.bin", 2, "x")?;
        write(&r, "a/sub/x.txt", 0, "x")?;
        write(&r, "a/sub/deeper/y.bin", 2, "x")?;
        write(&r, "proj/package.json", 0, "{}")?;
        write(&r, "proj/package-lock.json", 0, "{}")?;
        write(&r, "proj/node_modules/lib/index.js", 0, "x")?;
        write(&r, "proj/node_modules/lib/big.bin", 2, "x")?;
        write(&r, "gone/z.txt", 0, "x")?;
        write(&r, "repl/old.bin", 2, "x")?;
        write(&r, "ren/r.txt", 0, "x")?;
        write(&r, "v/lib/x.py", 0, "x")?;
        write(&r, "中文 目录/e\u{301}.txt", 0, "x")?;

        let tree = scan(&r);
        let mut live = LiveIndex::new(0);

        write(&r, "a/new.txt", 0, "x")?;
        std::fs::remove_file(format!("{r}/a/big.bin"))?;
        write(&r, "a/big2.bin", 3, "x")?;
        std::fs::remove_dir_all(format!("{r}/a/sub/deeper"))?;
        write(&r, "proj/node_modules/lib/extra.bin", 2, "x")?;
        std::fs::remove_dir_all(format!("{r}/gone"))?;
        std::fs::remove_dir_all(format!("{r}/repl"))?;
        write(&r, "repl/new.bin", 2, "x")?;
        std::fs::rename(format!("{r}/ren"), format!("{r}/ren2"))?;
        write(&r, "newdir/n1/n2/f.bin", 2, "x")?;
        write(&r, "newdir/node_modules/m/i.js", 0, "x")?;
        write(&r, "v/pyvenv.cfg", 0, "home = /usr/bin")?;
        write(&r, "中文 目录/e\u{301}.txt", 0, "longer text now")?;

        // What FSEvents would report: every directory whose entries changed, including removed ones.
        let s = update(
            &tree,
            &mut live,
            &r,
            &[
                "",
                "a",
                "a/sub",
                "a/sub/deeper",
                "proj/node_modules/lib",
                "gone",
                "repl",
                "ren",
                "ren2",
                "newdir/n1/n2",
                "v",
                "中文 目录",
            ],
        );
        assert!(s.changed > 0);
        assert!(tree.detached_count() > 0);
        expect_same(&tree, &scan(&r));
        Ok(())
    }

    #[test]
    fn saved_patched_tree_keeps_growing() -> std::io::Result<()> {
        let f = Fixture::new("savedPatchedTreeKeepsGrowing")?;
        let r = data_root(&f);
        for i in 0..50 {
            write(&r, &format!("d{i}/f.txt"), 0, "x")?;
        }
        write(&r, "keep/big.bin", 2, "x")?;
        let tree = scan(&r);
        let mut live = LiveIndex::new(0);
        std::fs::remove_dir_all(format!("{r}/d3"))?;
        write(&r, "added/x.bin", 2, "x")?;
        let _ = update(&tree, &mut live, &r, &["", "d3"]);
        let uuid = [
            0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 1, 2, 3, 4, 5, 6, 7, 8,
        ];
        tree.set_events(42, Some(uuid));

        let url = PathBuf::from(format!("{}/../index.bin", f.root));
        tree.save(&url)?;
        let loaded = ScanTree::load(&url)?;
        assert_eq!(loaded.detached_count(), 0);
        assert_eq!(loaded.event_id(), 42);
        assert_eq!(loaded.events_uuid(), tree.events_uuid());
        expect_same(&loaded, &tree);

        // The loaded tree must accept new nodes past its last loaded chunk.
        for i in 0..30 {
            write(&r, &format!("more{i}/sub/f.bin"), 1, "x")?;
        }
        std::fs::remove_dir_all(format!("{r}/keep"))?;
        let _ = update(&loaded, &mut live, &r, &["", "keep"]);
        expect_same(&loaded, &scan(&r));
        Ok(())
    }

    #[test]
    fn big_folded_folders_wait_their_turn() -> std::io::Result<()> {
        let f = Fixture::new("bigFoldedFoldersWaitTheirTurn")?;
        let r = data_root(&f);
        write(&r, "app/package.json", 0, "{}")?;
        for i in 0..12 {
            write(&r, &format!("app/node_modules/m{i}/i.js"), 0, "x")?;
        }
        write(&r, "small/node_modules/x/i.js", 0, "x")?;
        let tree = scan(&r);
        let mut live = LiveIndex::new(0);
        live.big_files = 5;
        live.folded_cooldown = 0.0;

        write(&r, "app/node_modules/m0/extra.bin", 2, "x")?;
        write(&r, "small/node_modules/x/extra.bin", 2, "x")?;
        let _ = update(
            &tree,
            &mut live,
            &r,
            &["app/node_modules/m0", "small/node_modules/x"],
        );
        let big = tree
            .find(&format!("{r}/app/node_modules"))
            .expect("node_modules");
        let small = tree
            .find(&format!("{r}/small/node_modules"))
            .expect("node_modules");
        assert!(tree.node(big).flags() & F_STALE != 0);
        assert!(tree.node(small).flags() & F_STALE == 0);
        assert!(tree.size(small) > 2_000_000);
        assert!(tree.size(big) < 1_000_000);
        assert_eq!(live.stale_count(), 1);

        // The flag survives a save, so the event id may move on.
        let url = PathBuf::from(format!("{}/../stale.bin", f.root));
        tree.save(&url)?;
        let loaded = ScanTree::load(&url)?;
        let big2 = loaded
            .find(&format!("{r}/app/node_modules"))
            .expect("node_modules");
        assert!(loaded.node(big2).flags() & F_STALE != 0);

        // In the app, the first sighting starts the clock; once it runs out, the folder is rescanned.
        let mut app = LiveIndex::new(0);
        app.big_files = 5;
        app.folded_cooldown = 0.0;
        let mut plan = app.prepare(&loaded, Mode::Live, fmt::now());
        assert_eq!(plan.count(), 0);
        let out = app.perform(&plan);
        let _ = app.apply(&loaded, &out, fmt::now());
        std::thread::sleep(Duration::from_millis(100));
        plan = app.prepare(&loaded, Mode::Live, fmt::now());
        assert_eq!(plan.count(), 1);
        let out = app.perform(&plan);
        let _ = app.apply(&loaded, &out, fmt::now());
        assert_eq!(app.stale_count(), 0);
        expect_same(&loaded, &scan(&r));
        Ok(())
    }

    #[test]
    fn privacy_prompting_folders_are_never_opened() -> std::io::Result<()> {
        let f = Fixture::new("privacyPromptingFoldersAreNeverOpened")?;
        let r = data_root(&f);
        write(&r, "Downloads/a.bin", 2, "x")?;
        write(&r, "ok/b.txt", 0, "x")?;
        let o = ScanOptions {
            skip: vec![format!("{r}/Downloads")],
            ..ScanOptions::default()
        };
        let tree = ScanTree::scan(std::slice::from_ref(&r), None, &o, None, None).expect("scan");
        let dl = tree.find(&format!("{r}/Downloads")).expect("Downloads");
        assert!(tree.node(dl).flags() & F_DENIED != 0);
        assert_eq!(tree.size(dl), 0);

        let mut live = LiveIndex::new(0);
        live.skip = vec![format!("{r}/Downloads"), format!("{r}/Later")];
        write(&r, "Downloads/c.bin", 2, "x")?;
        write(&r, "Later/d.bin", 2, "x")?;
        write(&r, "ok/e.bin", 2, "x")?;
        let _ = update(&tree, &mut live, &r, &["", "Downloads", "Later", "ok"]);
        assert_eq!(tree.size(dl), 0);
        assert_eq!(
            tree.find(&format!("{r}/Later")).map(|n| tree.size(n)),
            Some(0)
        );
        assert!(tree.find(&format!("{r}/ok")).map_or(0, |n| tree.size(n)) > 2_000_000);
        Ok(())
    }

    #[test]
    fn fs_events_drive_the_update() -> std::io::Result<()> {
        let f = Fixture::new("fsEventsDriveTheUpdate")?;
        let r = data_root(&f);
        write(&r, "one/a.txt", 0, "x")?;
        write(&r, "two/b.bin", 2, "x")?;
        let tree = scan(&r);
        let mut live = LiveIndex::new(0);
        assert!(live.watcher.start());

        std::thread::sleep(Duration::from_millis(300));

        write(&r, "one/new.bin", 2, "x")?;
        std::fs::remove_dir_all(format!("{r}/two"))?;
        write(&r, "three/deep/c.bin", 2, "x")?;

        // FSEvents latency is one second; wait for our folders to show up.
        let mut plan = None;
        for _ in 0..40 {
            std::thread::sleep(Duration::from_millis(250));
            if live.watcher.pending_count() > 0 {
                let p = live.prepare(&tree, Mode::CatchUp, fmt::now());
                if p.count() > 0 {
                    plan = Some(p);
                    break;
                }
            }
        }
        let p = plan.expect("FSEvents reported nothing within 10 s");
        let out = live.perform(&p);
        let _ = live.apply(&tree, &out, fmt::now());
        // Late events for the same changes are harmless: apply whatever else arrives.
        std::thread::sleep(Duration::from_millis(1500));
        let p = live.prepare(&tree, Mode::CatchUp, fmt::now());
        let out = live.perform(&p);
        let _ = live.apply(&tree, &out, fmt::now());
        live.watcher.stop();
        expect_same(&tree, &scan(&r));
        assert!(tree.event_id() > 0);
        Ok(())
    }

    #[test]
    fn reset_after_compact_re_adopts_stale_without_stale_node_ids() -> std::io::Result<()> {
        let f = Fixture::new("resetAfterCompact")?;
        let r = data_root(&f);
        write(&r, "keep/a.bin", 2, "x")?;
        write(&r, "drop_me/b.bin", 2, "y")?;
        let tree = scan(&r);
        let mut live = LiveIndex::new(0);
        let drop_node = tree.find(&format!("{r}/drop_me")).expect("drop_me");
        let keep_node = tree.find(&format!("{r}/keep")).expect("keep");

        std::fs::remove_dir_all(format!("{r}/drop_me"))?;
        let _ = update(&tree, &mut live, &r, &[""]);
        assert!(tree.detached_count() > 0);

        // Seed internal maps with pre-compaction NodeIDs (including a detached node) and mark `keep` stale.
        live.last_refresh.insert(drop_node, 100.0);
        live.slowness.insert(drop_node, 2.5);
        live.stale.insert(drop_node);
        tree.node(keep_node).or_flags(F_STALE);

        let compacted = tree.compact();
        live.reset_after_compact();
        assert!(live.last_refresh.is_empty());
        assert!(live.slowness.is_empty());
        assert!(live.stale.is_empty());
        assert!(!live.adopted);

        // Next `prepare` on the compacted tree must not panic and must re-adopt `F_STALE`.
        let plan = live.prepare(&compacted, Mode::CatchUp, fmt::now());
        assert!(live.adopted);
        assert!(plan.count() >= 1);
        Ok(())
    }
}
