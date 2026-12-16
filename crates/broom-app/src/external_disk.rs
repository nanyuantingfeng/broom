//! One external disk with its own index and findings. It is not followed live: it is scanned
//! when it shows up (plugged in, or present at launch), on Rescan, and after Clean Up. What the
//! last scan found is shown meanwhile.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use disk_core::model::{Report, Thing, ThingKind};
use disk_core::report_store as rs;
use disk_core::store;
use disk_core::tree::{Cancellation, ScanTree};
use disk_core::volume::ExternalVolume;

use crate::app_model::{Phase, ScanNumbers};

pub struct ExternalDisk {
    /// The volume UUID.
    pub id: String,
    pub volume: ExternalVolume,
    pub tree: Option<Arc<ScanTree>>,
    pub report: Option<Report>,
    /// Only `Idle`, `Scanning` and `Recognizing` are used. The progress count is kept apart so
    /// its ticks redraw only the label showing it.
    pub phase: Phase,
    /// Files read so far by the running scan.
    pub scanned_files: u64,
    pub scan_progress: ScanNumbers,
    /// Bumped whenever `tree` is replaced.
    pub tree_revision: u64,
    /// Stops the running scan when the disk is about to be ejected, so it isn't "in use".
    pub cancel_scan: Option<Cancellation>,
}

impl ExternalDisk {
    pub fn new(volume: ExternalVolume) -> ExternalDisk {
        ExternalDisk {
            id: volume.uuid.clone(),
            volume,
            tree: None,
            report: None,
            phase: Phase::Idle,
            scanned_files: 0,
            scan_progress: ScanNumbers::default(),
            tree_revision: 0,
            cancel_scan: None,
        }
    }

    pub fn things_slice(&self) -> &[Thing] {
        self.report
            .as_ref()
            .map(|r| r.things.as_slice())
            .unwrap_or(&[])
    }

    pub fn things(&self) -> Vec<Thing> {
        self.things_slice().to_vec()
    }

    pub fn is_busy(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub fn reclaimable(&self) -> u64 {
        self.things_slice().iter().map(Thing::reclaimable).sum()
    }

    pub fn occupied(&self, kind: ThingKind) -> u64 {
        self.things_slice()
            .iter()
            .filter(|t| t.kind == kind)
            .map(|t| t.bytes)
            .sum()
    }

    pub fn index_path(&self) -> PathBuf {
        store::index_path(&self.id)
    }

    pub fn report_path(&self) -> PathBuf {
        rs::report_path_for(&self.id)
    }

    /// Removes cleaned items from the findings.
    pub fn drop_items(&mut self, ids: &HashSet<String>, save: bool) {
        let Some(mut r) = self.report.take() else {
            return;
        };
        for t in r.things.iter_mut() {
            t.items.retain(|i| !ids.contains(&i.id));
        }
        r.things.retain(|t| !t.items.is_empty());
        if save {
            let to_save = r.clone();
            let url = self.report_path();
            self.report = Some(r);
            std::thread::spawn(move || rs::save(&to_save, &url));
        } else {
            self.report = Some(r);
        }
    }
}
