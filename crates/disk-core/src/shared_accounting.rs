//! Answers "if I delete these roots, how much space really comes back?" for trees that share
//! data through APFS clones or hard links (uv cache + .venv, pnpm store + node_modules, ...).
//! A shared group is only freed when every member of it is deleted.

use std::collections::{HashMap, HashSet};

use crate::fastscan::ScanOptions;
use crate::tree::{NodeID, ScanTree};

const HL_TAG: u64 = 1 << 63;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Freed {
    /// Unshared data in the deleted roots.
    pub own: u64,
    /// Shared groups whose members are all deleted.
    pub shared: u64,
    /// Shared data still referenced elsewhere.
    pub trapped: u64,
}

impl Freed {
    pub fn total(&self) -> u64 {
        self.own + self.shared
    }
}

pub struct SharedAccounting {
    pub roots: Vec<String>,
    /// Own (unshared) bytes per root.
    pub own_bytes: Vec<u64>,
    /// Bytes per root that live in shared groups (as seen from that root).
    pub shared_bytes: Vec<u64>,
    groups: Vec<Group>,
    members: Vec<(i32, i32)>,
}

struct Group {
    alloc: u64,
    refs: u32,
    start: usize,
    count: usize,
}

impl SharedAccounting {
    pub fn new(roots: &[String]) -> Option<SharedAccounting> {
        let o = ScanOptions {
            collect_shared: true,
            ..ScanOptions::default()
        };
        let tree = ScanTree::scan(roots, None, &o, None, None)?;
        let root_nodes = tree.children(ScanTree::ROOT);
        let mut root_index: HashMap<NodeID, i32> = HashMap::new();
        for r in &root_nodes {
            if let Some(idx) = roots.iter().position(|x| x == tree.name(*r)) {
                root_index.insert(*r, idx as i32);
            }
        }
        let mut own_bytes = vec![0u64; roots.len()];
        let mut shared_bytes = vec![0u64; roots.len()];
        for (r, idx) in &root_index {
            own_bytes[*idx as usize] = tree.node(*r).t_alloc();
            shared_bytes[*idx as usize] = tree.node(*r).t_shared();
        }
        // Map every record's node to its root, then group by key.
        let mut node_root: HashMap<NodeID, i32> = HashMap::new();
        let mut recs: Vec<(u64, u64, u64, u32, i32)> =
            Vec::with_capacity(tree.shared_records().len());
        for r in tree.shared_records() {
            let root: i32 = if let Some(c) = node_root.get(&r.node) {
                *c
            } else {
                let c = root_index
                    .get(&tree.scan_root_of(r.node))
                    .copied()
                    .unwrap_or(-1);
                node_root.insert(r.node, c);
                c
            };
            recs.push((r.key, r.ino, r.alloc, r.refs, root));
        }
        recs.sort_by_key(|r| (r.0, r.1));
        let mut groups = Vec::new();
        let mut members = Vec::new();
        let mut per_root: Vec<(i32, i32)> = Vec::new();
        let mut i = 0;
        while i < recs.len() {
            let mut j = i;
            while j < recs.len() && recs[j].0 == recs[i].0 {
                j += 1;
            }
            let is_hard_link = recs[i].0 & HL_TAG != 0;
            per_root.clear();
            let mut last_ino = 0;
            for (offset, rec) in recs[i..j].iter().enumerate() {
                // Clones count distinct inodes; plain hard links count names.
                if !is_hard_link && offset > 0 && rec.1 == last_ino {
                    continue;
                }
                last_ino = rec.1;
                if let Some(slot) = per_root.iter_mut().find(|(r, _)| *r == rec.4) {
                    slot.1 += 1;
                } else {
                    per_root.push((rec.4, 1));
                }
            }
            let start = members.len();
            let count = per_root.len();
            members.extend_from_slice(&per_root);
            groups.push(Group {
                alloc: recs[i].2,
                refs: recs[i].3,
                start,
                count,
            });
            i = j;
        }
        Some(SharedAccounting {
            roots: roots.to_vec(),
            own_bytes,
            shared_bytes,
            groups,
            members,
        })
    }

    pub fn freed(&self, deleting: &HashSet<usize>) -> Freed {
        let mut f = Freed::default();
        for r in deleting {
            if *r < self.own_bytes.len() {
                f.own += self.own_bytes[*r];
            }
        }
        for g in &self.groups {
            let mut in_set = 0;
            let mut touched = false;
            for m in &self.members[g.start..g.start + g.count] {
                if deleting.contains(&(m.0 as usize)) {
                    in_set += m.1;
                    touched = true;
                }
            }
            if !touched {
                continue;
            }
            if g.refs > 0 && in_set as u32 >= g.refs {
                f.shared += g.alloc;
            } else {
                f.trapped += g.alloc;
            }
        }
        f
    }
}
