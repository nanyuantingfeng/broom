//! The tree as the rest of the engine sees it: convenience over the scanner's node array, with
//! paths spelled the way users see them.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use crate::fastscan::{
    self, Entry, F_COLLAPSED, F_DIR, Listing, NONE, Node, ScanOptions, ScanProgress, SharedRec,
    Tree, TreeStats,
};
use crate::firmlinks;

pub type NodeID = u32;

/// Stops a running scan from another thread; the scan then returns `None`.
pub use fastscan::Cancellation;

/// The whole-disk (or targeted) size tree the scanner produces. Cheap to share (`Arc`): every
/// field is an atomic, so a live update and a recognizer may hold it at once.
pub struct ScanTree {
    pub raw: Tree,
}

impl std::fmt::Debug for ScanTree {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ScanTree({} nodes)", self.count())
    }
}

impl ScanTree {
    pub const ROOT: NodeID = 0;

    pub fn count(&self) -> usize {
        self.raw.count() as usize
    }

    pub fn stats(&self) -> TreeStats {
        self.raw.stats()
    }

    #[inline]
    pub fn node(&self, i: NodeID) -> &Node {
        self.raw.node(i)
    }

    pub fn name(&self, i: NodeID) -> &str {
        self.node(i).name()
    }

    /// The raw (data-volume) absolute path of node `i`.
    pub fn raw_path(&self, i: NodeID) -> String {
        self.raw.raw_path(i)
    }

    /// The path as users see it (`/Users/…` rather than `/System/Volumes/Data/Users/…`).
    pub fn path(&self, i: NodeID) -> String {
        firmlinks::user_path(&self.raw_path(i))
    }

    pub fn parent(&self, i: NodeID) -> Option<NodeID> {
        let p = self.node(i).parent();
        (p != NONE).then_some(p)
    }

    pub fn children(&self, i: NodeID) -> Vec<NodeID> {
        let mut out = Vec::new();
        let mut c = self.node(i).first_child();
        while c != NONE {
            out.push(c);
            c = self.node(c).next_sibling();
        }
        out
    }

    /// Children sorted by occupied size, largest first.
    pub fn sorted_children(&self, i: NodeID) -> Vec<NodeID> {
        let mut out = self.children(i);
        out.sort_by_key(|&c| std::cmp::Reverse(self.size(c)));
        out
    }

    /// Occupied bytes; data shared by clones / hard links is split evenly across its members.
    pub fn size(&self, i: NodeID) -> u64 {
        let n = self.node(i);
        n.t_alloc() + n.t_shared()
    }

    pub fn is_dir(&self, i: NodeID) -> bool {
        self.node(i).flags() & F_DIR != 0
    }

    /// Removed by a live update; such nodes are unreachable but keep their index.
    pub fn is_detached(&self, i: NodeID) -> bool {
        self.node(i).flags() & fastscan::F_DETACHED != 0
    }

    pub fn has_flag(&self, i: NodeID, flag: u32) -> bool {
        self.node(i).flags() & flag != 0
    }

    pub fn has_marker(&self, i: NodeID, marker: u32) -> bool {
        self.node(i).markers() & marker != 0
    }

    /// Newest modification time in the subtree, as unix seconds.
    pub fn newest(&self, i: NodeID) -> Option<f64> {
        let t = self.node(i).t_newest();
        (t > 0).then_some(t as f64)
    }

    /// Total for the whole tree with shared data counted once.
    pub fn unique_total(&self) -> u64 {
        self.node(Self::ROOT).t_alloc() + self.stats().shared_unique
    }

    /// Finds the node for an absolute path (either spelling), if it lies inside a scan root.
    pub fn find(&self, path: &str) -> Option<NodeID> {
        let std = crate::paths::standardize(path);
        if let Some((node, true)) = self.nearest(&std) {
            return Some(node);
        }
        let data = firmlinks::data_path(&std);
        if data != std
            && let Some((node, true)) = self.nearest(&data)
        {
            return Some(node);
        }
        None
    }

    /// The deepest node on a raw (data-volume) path, and whether it is the path itself.
    pub fn nearest(&self, raw_path: &str) -> Option<(NodeID, bool)> {
        self.raw.find(raw_path.as_bytes())
    }

    pub fn depth(&self, i: NodeID) -> usize {
        let mut d = 0;
        let mut cur = i;
        while let Some(p) = self.parent(cur) {
            d += 1;
            cur = p;
        }
        d
    }

    /// The FSEvents id this tree is current up to (0: unknown, e.g. an older index).
    pub fn event_id(&self) -> u64 {
        self.stats().event_id
    }

    /// The FSEvents database the event id belongs to; `None` when none was recorded.
    pub fn events_uuid(&self) -> Option<[u8; 16]> {
        let u = self.stats().events_uuid;
        (!u.iter().all(|&b| b == 0)).then_some(u)
    }

    pub fn set_events(&self, id: u64, uuid: Option<[u8; 16]>) {
        self.raw.set_events(id, uuid);
    }

    /// Records that the tree matches the disk as of now.
    pub fn touch(&self) {
        self.raw.touch()
    }

    /// Nodes left unreachable by live updates (dropped when the tree is saved).
    pub fn detached_count(&self) -> u64 {
        self.stats().detached
    }

    /// When the tree last matched the disk (unix seconds).
    pub fn updated_at(&self) -> f64 {
        self.stats().created_at
    }

    /// Depth-first walk. Return false from the visitor to skip a node's children.
    pub fn walk(&self, start: NodeID, mut visit: impl FnMut(NodeID) -> bool) {
        let mut stack = vec![start];
        while let Some(i) = stack.pop() {
            if !visit(i) {
                continue;
            }
            let mut c = self.node(i).first_child();
            while c != NONE {
                stack.push(c);
                c = self.node(c).next_sibling();
            }
        }
    }

    pub fn shared_records(&self) -> &[SharedRec] {
        &self.raw.shared
    }

    /// The scan root (depth-1 node) that contains `i`.
    pub fn scan_root_of(&self, i: NodeID) -> NodeID {
        let mut cur = i;
        while let Some(p) = self.parent(cur) {
            if p == Self::ROOT {
                break;
            }
            cur = p;
        }
        cur
    }

    // ---- persistence

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        self.raw.save(path)
    }

    pub fn load(path: &Path) -> std::io::Result<ScanTree> {
        Ok(ScanTree {
            raw: Tree::load(path)?,
        })
    }

    /// Drops detached nodes accumulated by live updates, reclaiming RAM.
    pub fn compact(&self) -> ScanTree {
        ScanTree {
            raw: self.raw.compact(),
        }
    }

    // ---- synthetic trees

    /// A tree made from folder sizes instead of a scan; nothing is read from disk. Used for the
    /// app's demo mode and for tests.
    ///
    /// `folders` maps absolute paths inside `root` to the bytes held directly in each folder;
    /// missing parent folders are created. Folders in `folded` are one block, like
    /// `node_modules` in a real scan.
    pub fn synthetic(
        root: &str,
        folders: &HashMap<String, u64>,
        folded: &BTreeSet<String>,
        modified: f64,
    ) -> Option<ScanTree> {
        let root = crate::paths::standardize(root);
        let mut own: HashMap<String, u64> = HashMap::from([(root.clone(), 0)]);
        let mut kids: HashMap<String, BTreeSet<String>> = HashMap::new();
        for (path, bytes) in folders {
            let mut p = crate::paths::standardize(path);
            if !p.starts_with(&format!("{root}/")) {
                continue;
            }
            *own.entry(p.clone()).or_insert(0) += bytes;
            while p != root {
                let parent = crate::paths::deleting_last(&p);
                kids.entry(parent.clone())
                    .or_default()
                    .insert(crate::paths::last_component(&p).to_string());
                own.entry(parent.clone()).or_insert(0);
                p = parent;
            }
        }
        let tree = ScanTree {
            raw: Tree::create(std::slice::from_ref(&root)),
        };
        let mtime = modified as i64;
        let mut ino: u64 = 1;
        let mut queue = vec![root];
        while let Some(dir) = queue.pop() {
            let Some(hit) = tree.nearest(&dir).filter(|h| h.1) else {
                continue;
            };
            let names: Vec<String> = kids.get(&dir).into_iter().flatten().cloned().collect();
            ino += 1;
            let subs: Vec<Entry> = names
                .iter()
                .map(|name| Entry {
                    name: name.clone(),
                    flags: F_DIR
                        | if folded.contains(&format!("{dir}/{name}")) {
                            F_COLLAPSED
                        } else {
                            0
                        },
                    ino,
                    alloc: 0,
                    shared: 0,
                    logical: 0,
                    mtime,
                })
                .collect();
            let bytes = own.get(&dir).copied().unwrap_or(0);
            let l = Listing {
                ino,
                self_mtime: mtime,
                markers: 0,
                collapse_self: false,
                alloc: bytes,
                shared: 0,
                logical: bytes,
                mtime,
                img_bytes: 0,
                vid_bytes: 0,
                aud_bytes: 0,
                model_bytes: 0,
                nfiles: u32::from(bytes > 0),
                img_count: 0,
                bigs: Vec::new(),
                subs,
            };
            tree.raw.apply_listing(hit.0, &l, None);
            queue.extend(names.iter().map(|n| format!("{dir}/{n}")));
        }
        Some(tree)
    }

    // ---- scanning

    /// Blocking scan. `progress` is called about ten times a second from a helper thread.
    /// `root_flags[i]` may hold `F_COLLAPSED` / `F_PACKAGE` to scan that root folded.
    pub fn scan(
        roots: &[String],
        root_flags: Option<&[u32]>,
        options: &ScanOptions,
        cancellation: Option<&Cancellation>,
        progress: Option<Box<dyn FnMut(ScanProgress) + Send>>,
    ) -> Option<ScanTree> {
        let mut progress = progress;
        fastscan::scan(roots, root_flags, options, cancellation, &mut progress)
            .map(|raw| ScanTree { raw })
    }
}
