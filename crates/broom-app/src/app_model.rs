//! The app's state: the index, the live loop, the report, the selection, cleanup, and the small
//! dialogs that used to be AppKit alerts. Views read it; it owns every background job.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use disk_core::agent_sessions::{
    self, AgentKind, AgentSessionEntry, AgentSessionsReport, SessionEntryKind,
};
use disk_core::fastscan::ScanOptions;
use disk_core::fmt::{self as fmtx, now};
use disk_core::live_index::{DiskWatcher, LiveIndex, Mode};
use disk_core::model::{Plan, Planner, ReclaimAction, ReclaimItem, Report, Thing, ThingKind, Tier};
use disk_core::reclaim::{Executor, Outcome, Status};
use disk_core::recognizers;
use disk_core::report_store as rs;
use disk_core::startup::{self, StartupGroup, StartupItem, StartupKind};
use disk_core::store::Store;
use disk_core::system_scan::{
    self, SystemCategory, SystemCategoryKind, SystemJunkGroup, SystemScanReport,
};
use disk_core::tree::{Cancellation, ScanTree};
use disk_core::volume::VolumeInfo;
use disk_core::{firmlinks, paths, privacy, privileged};
use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui_kit::*;

use crate::external_disk::ExternalDisk;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Section {
    Overview,
    Project,
    Media,
    DevCache,
    Model,
    LargeFiles,
    Apps,
    AppData,
    Browsers,
    Disk,
    Timeline,
}

impl Section {
    /// Sections the sidebar groups under "Reclaim".
    pub const RECLAIM: [Section; 7] = [
        Section::Project,
        Section::Media,
        Section::DevCache,
        Section::Model,
        Section::LargeFiles,
        Section::Apps,
        Section::AppData,
    ];
    /// The sidebar's last group.
    pub const EXPLORE: [Section; 2] = [Section::Disk, Section::Timeline];

    pub fn kind(&self) -> Option<ThingKind> {
        Some(match self {
            Section::Project => ThingKind::Project,
            Section::Media => ThingKind::Media,
            Section::DevCache => ThingKind::DevCache,
            Section::Model => ThingKind::Model,
            Section::Apps => ThingKind::App,
            Section::AppData => ThingKind::AppData,
            Section::LargeFiles => ThingKind::LargeFile,
            Section::Browsers => ThingKind::Browser,
            _ => return None,
        })
    }

    pub fn title(&self) -> String {
        match self {
            Section::Overview => fmtx::l("概览", "Overview"),
            Section::Disk => fmtx::l("全盘", "Whole Disk"),
            Section::Timeline => fmtx::l("时间线", "Timeline"),
            s => s.kind().expect("reclaim sections name a kind").title(),
        }
    }
}

/// What the window shows: a section about the startup disk, an external disk, System Scan,
/// Startup Items, or Settings.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Page {
    Section(Section),
    /// An external disk, by volume UUID.
    Disk(String),
    /// Structured System Junk Scan (system caches/logs, per-app caches/logs, internet junk).
    SystemScan,
    /// AI Agent Sessions organizer & cleanup (Claude Code, Codex, Antigravity, Cursor, etc.).
    AgentSessions,
    /// macOS Startup & Login Items manager.
    StartupItems,
    /// In-window Settings page rendered in the main body area.
    Settings,
}

pub fn kind_color(kind: ThingKind) -> Rgba {
    match kind {
        ThingKind::Project => rgb(0x0a84ff),
        ThingKind::Media => rgb(0xff375f),
        ThingKind::DevCache => rgb(0xff9f0a),
        ThingKind::Model => rgb(0xbf5af2),
        ThingKind::App => rgb(0x5e5ce6),
        ThingKind::AppData => rgb(0x30d0c0),
        ThingKind::System => rgb(0x8e8e93),
        ThingKind::LargeFile => rgb(0xac7e4e),
        ThingKind::Browser => rgb(0x40c8e0),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Phase {
    Idle,
    Loading,
    Scanning {
        files: u64,
        bytes: u64,
    },
    Recognizing(String),
    Cleaning {
        current: String,
        done: usize,
        total: usize,
    },
}

/// Whether the index follows the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveState {
    Off,
    /// Replaying what changed while the app was not running.
    CatchingUp,
    Live,
}

/// How one row of the Clean Up page went.
#[derive(Clone, Debug, PartialEq)]
pub enum RowState {
    Waiting,
    Running,
    Done,
    Skipped(String),
    Failed(String),
    /// Stopped before its turn came.
    NotRun,
}

impl RowState {
    pub fn message(&self) -> Option<&str> {
        match self {
            RowState::Skipped(m) | RowState::Failed(m) => Some(m),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub item: ReclaimItem,
    pub color: Rgba,
    /// The group it is in, shown for items without a path of their own ("Cookie" of which browser).
    pub group: Option<String>,
    pub state: RowState,
    /// What the running item waits for, when that is the person (Finder asking for a password).
    pub note: Option<String>,
}

impl Row {
    pub fn id(&self) -> &str {
        &self.item.id
    }
}

/// One Clean Up run. The window shows it full size from the first item until it is closed.
#[derive(Clone, Debug)]
pub struct CleanRun {
    pub rows: Vec<Row>,
    /// The external disk being cleaned; None is the startup disk.
    pub disk_name: Option<String>,
    /// What the plan expects to free.
    pub estimate: u64,
    pub started: f64,
    /// Measured from the volume's free space, not estimated. It only grows, so other programs
    /// writing meanwhile don't make it jump back.
    freed: u64,
    /// The running item is cut short at its next step; the rest don't start.
    stopping: bool,
    /// An item was cut short, so the run ended as stopped even with nothing left to start.
    pub interrupted: bool,
    pub finished_at: Option<f64>,
}

impl CleanRun {
    fn new(items: &[ReclaimItem], things: &[Thing], disk_name: Option<String>) -> CleanRun {
        let mut kinds: HashMap<&str, (ThingKind, String)> = HashMap::new();
        for t in things {
            for i in &t.items {
                kinds
                    .entry(i.id.as_str())
                    .or_insert((t.kind, t.title.clone()));
            }
        }
        CleanRun {
            rows: items
                .iter()
                .map(|item| {
                    let (kind, group) = kinds
                        .get(item.id.as_str())
                        .cloned()
                        .unwrap_or((ThingKind::System, String::new()));
                    Row {
                        item: item.clone(),
                        color: kind_color(kind),
                        group: Some(group).filter(|g| !g.is_empty()),
                        state: RowState::Waiting,
                        note: None,
                    }
                })
                .collect(),
            disk_name,
            estimate: items.iter().map(|i| i.estimate).sum(),
            started: now(),
            freed: 0,
            stopping: false,
            interrupted: false,
            finished_at: None,
        }
    }

    pub fn finished(&self) -> bool {
        self.finished_at.is_some()
    }

    pub fn freed(&self) -> u64 {
        self.freed
    }

    pub fn stopping(&self) -> bool {
        self.stopping
    }

    pub fn current(&self) -> Option<&Row> {
        self.rows.iter().find(|r| r.state == RowState::Running)
    }

    /// Items whose turn is over.
    pub fn settled(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.state != RowState::Waiting && r.state != RowState::Running)
            .count()
    }

    pub fn done(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.state == RowState::Done)
            .count()
    }

    pub fn skipped(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| matches!(r.state, RowState::Skipped(_)))
            .count()
    }

    pub fn failed(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| matches!(r.state, RowState::Failed(_)))
            .count()
    }

    pub fn not_run(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.state == RowState::NotRun)
            .count()
    }

    /// Done items that went to the Trash: that space comes back when the Trash is emptied.
    pub fn trashed(&self) -> u64 {
        self.rows
            .iter()
            .filter(|r| r.state == RowState::Done && r.item.action.is_trash_only())
            .map(|r| r.item.estimate)
            .sum()
    }

    fn measure(&mut self, free_now: u64, before: u64) {
        if free_now > before && free_now - before > self.freed {
            self.freed = free_now - before;
        }
    }

    /// Demo mode: nothing is measured.
    fn add(&mut self, bytes: u64) {
        self.freed += bytes;
    }

    /// Arrives a moment after the executor said it, so only a row still running takes it.
    fn note(&mut self, text: String, row: usize) {
        if self.rows[row].state == RowState::Running {
            self.rows[row].note = Some(text);
        }
    }

    fn finish(&mut self) {
        for r in self
            .rows
            .iter_mut()
            .filter(|r| r.state == RowState::Waiting)
        {
            r.state = RowState::NotRun;
        }
        self.finished_at = Some(now());
    }
}

/// What pressing a message box's button does.
#[derive(Clone, Debug, PartialEq)]
pub enum AlertAction {
    Close,
    /// Download if needed, install, reopen.
    Update,
    OpenUrl(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct AlertButton {
    pub title: String,
    pub action: AlertAction,
}

/// A message box with buttons, as `NSAlert` showed one.
#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub title: String,
    pub text: String,
    pub buttons: Vec<AlertButton>,
}

/// A question the executor waits for on its own thread: may this program be forced to quit?
#[derive(Clone, Debug, PartialEq)]
pub struct ForceQuitPrompt {
    pub item_label: String,
    pub executable: String,
    pub pid: i32,
}

/// A scan's progress as the sidebar and the disk page show it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanNumbers {
    pub files: u64,
    pub bytes: u64,
}

/// Hands values from background threads to the foreground's polling loop.
pub type Relay<T> = Arc<Mutex<Option<T>>>;

pub fn relay<T>() -> Relay<T> {
    Arc::new(Mutex::new(None))
}

/// Precomputed O(1) summary metrics derived from `(report, selection)` so renders never
/// re-clone or re-scan `Vec<Thing>` dozens of times per frame.
#[derive(Clone, Debug, Default)]
struct CachedSummary {
    plan: Plan,
    undecided: u64,
    occupied: [u64; 9],
    reclaimable: [u64; 9],
    selected_bytes: [u64; 9],
    kind_count: [usize; 9],
    browser_records: usize,
}

fn kind_idx(k: ThingKind) -> usize {
    match k {
        ThingKind::Project => 0,
        ThingKind::Media => 1,
        ThingKind::DevCache => 2,
        ThingKind::Model => 3,
        ThingKind::App => 4,
        ThingKind::AppData => 5,
        ThingKind::System => 6,
        ThingKind::LargeFile => 7,
        ThingKind::Browser => 8,
    }
}

pub struct AppModel {
    /// What the recognizers found, adjusted to the current index (see `refresh_derived`).
    pub report: Option<Report>,
    /// Bumped whenever `report` or `selection` changes, letting observers skip redundant work.
    pub report_revision: u64,
    pub tree: Option<Arc<ScanTree>>,
    /// Bumped whenever the index changes in place.
    pub tree_revision: u64,
    pub volume: VolumeInfo,
    pub selection: HashSet<String>,
    pub phase: Phase,
    pub page: Page,
    /// Mounted external disks, each with its own scan and findings.
    pub externals: Vec<Entity<ExternalDisk>>,
    /// The disk Clean Up is about to work on; None is the startup disk.
    pub clean_disk: Option<Entity<ExternalDisk>>,
    /// External disk pages show the map instead of the list.
    pub show_disk_map: bool,
    /// The Clean Up run on screen. It stays after the run ends, as the result, until closed.
    pub clean_run: Option<CleanRun>,
    /// Set a second after the run ends; the page is then built again from the finished run.
    pub clean_run_settled: bool,
    pub history: Vec<rs::DayPoint>,
    /// The day the timeline breaks down thing by thing; None follows the latest.
    pub timeline_day: Option<String>,
    pub day_detail: Option<rs::DayDetail>,
    /// Documents, Downloads, Pictures… minus the things already counted inside them.
    pub user_files: u64,
    pub applications: u64,
    pub confirming: bool,
    /// The item the Clean Up sheet shows first: one just added from the map, below the fold otherwise.
    pub clean_focus: Option<String>,
    pub scan_started: Option<f64>,
    pub live_state: LiveState,
    /// Without it, folders macOS guards with a consent dialog are left alone.
    pub has_full_disk_access: bool,
    /// Recognizers are running in the background.
    pub refreshing: bool,
    /// When the index last changed because files changed.
    pub last_change: Option<f64>,
    /// The message box on screen, if any.
    pub alert: Option<Alert>,
    /// The question the executor is waiting for, if any.
    pub force_quit: Option<ForceQuitPrompt>,
    /// The updater, for the sidebar card and the update alerts.
    pub updater: Option<Entity<crate::updater::Updater>>,
    /// The helper, for Settings.
    pub helper: Option<Entity<crate::helper::Helper>>,
    /// Page to return to when leaving Settings via Escape or toolbar toggle.
    previous_page: Page,
    /// macOS startup & login items state.
    pub startup_groups: Vec<StartupGroup>,
    pub startup_loading: bool,
    pub startup_busy_ids: HashSet<String>,
    pub startup_error: Option<String>,
    /// Structured system junk scan (caches, logs, per-app run logs, internet junk).
    pub system_scan: Option<SystemScanReport>,
    pub system_scan_loading: bool,
    pub system_scan_selection: HashSet<String>,
    /// AI Agent sessions organizer & cleanup report.
    pub agent_sessions: Option<AgentSessionsReport>,
    pub agent_sessions_loading: bool,
    pub agent_sessions_selection: HashSet<String>,
    /// When confirming/running a System Scan or Agent Sessions cleanup instead of a disk category plan.
    pub clean_custom_items: Option<Vec<ReclaimItem>>,

    /// `--demo`: made-up data; nothing is read from or written to the disk.
    demo: Option<Arc<crate::demo::DemoData>>,
    /// The last recognition result, as it was; `report` is derived from it.
    base_report: Option<Report>,
    /// Index sizes of each item / thing path when `base_report` was made.
    baseline: HashMap<String, u64>,
    /// Precomputed per-kind totals and active plan (rebuilt only when report or selection changes).
    summary: CachedSummary,
    /// Cached per-day timeline breakdowns so clicking days doesn't re-query SQLite on the UI thread.
    day_details: HashMap<String, rs::DayDetail>,
    /// Boxes the user ticked or unticked themselves; kept across refreshes.
    user_on: HashSet<String>,
    user_off: HashSet<String>,
    cleaned: Option<(f64, HashSet<String>)>,

    live: Option<Arc<Mutex<LiveIndex>>>,
    live_stop: Arc<AtomicBool>,
    wake_tx: Option<futures::channel::mpsc::UnboundedSender<()>>,
    live_task: Option<Task<()>>,
    last_save: f64,
    dirty: bool,
    changed_since_recognition: u64,
    /// Size changes not shown yet: the UI redraws for a megabyte or more, or every 15 s.
    unshown_delta: i64,
    last_redraw: f64,
    /// Bounded single-owner background task slots (replaces unbounded Vec<Task> growth).
    scan_task: Option<Task<()>>,
    scan_cancel: Option<Cancellation>,
    clean_task: Option<Task<()>>,
    external_watch_task: Option<Task<()>>,
    external_scan_tasks: HashMap<String, Task<()>>,
    startup_task: Option<Task<()>>,
    system_scan_task: Option<Task<()>>,
    agent_sessions_task: Option<Task<()>>,
    pub(crate) snapshot_task: Option<Task<()>>,
    force_quit_answer: Option<std::sync::mpsc::Sender<bool>>,
    /// Set at the end of a step: recognize again, in the background (1) or up front (0).
    recognize_again: Option<u8>,
    /// Set by Stop: the item being cleaned sees it before its next step.
    clean_cancel: Arc<AtomicBool>,
}

impl EventEmitter<()> for AppModel {}

impl AppModel {
    pub fn set_page(&mut self, page: Page, cx: &mut Context<Self>) {
        if page == Page::Settings && self.page != Page::Settings {
            self.previous_page = self.page.clone();
        }
        self.page = page.clone();
        match page {
            Page::StartupItems if self.startup_groups.is_empty() && !self.startup_loading => {
                self.refresh_startup_items(cx);
            }
            Page::SystemScan if self.system_scan.is_none() && !self.system_scan_loading => {
                self.run_system_scan(cx);
            }
            Page::AgentSessions
                if self.agent_sessions.is_none() && !self.agent_sessions_loading =>
            {
                self.run_agent_sessions_scan(cx);
            }
            _ => {}
        }
        cx.notify();
    }

    pub fn is_demo(&self) -> bool {
        self.demo.is_some()
    }

    /// Zero-copy view of all recognized things on the startup disk.
    pub fn things_slice(&self) -> &[Thing] {
        self.report
            .as_ref()
            .map(|r| r.things.as_slice())
            .unwrap_or(&[])
    }

    pub fn things(&self) -> Vec<Thing> {
        self.things_slice().to_vec()
    }

    /// Things of one kind, most reclaimable first, then biggest.
    pub fn things_of(&self, kind: ThingKind) -> Vec<Thing> {
        let mut out: Vec<Thing> = self
            .things_slice()
            .iter()
            .filter(|t| t.kind == kind)
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            a.reclaimable()
                .cmp(&b.reclaimable())
                .reverse()
                .then_with(|| b.bytes.cmp(&a.bytes))
        });
        out
    }

    /// Recomputes O(1) summary stats whenever `report` or `selection` changes.
    fn rebuild_summary(&mut self) {
        let things = self
            .report
            .as_ref()
            .map(|r| r.things.as_slice())
            .unwrap_or(&[]);
        let mut summary = CachedSummary {
            plan: Planner::plan(things, Some(&self.selection)),
            ..Default::default()
        };
        let mut pending_reclaim: u64 = 0;
        let mut pending_things: Vec<&Thing> = Vec::new();
        for t in things {
            let idx = kind_idx(t.kind);
            summary.occupied[idx] += t.bytes;
            let rec = t.reclaimable();
            summary.reclaimable[idx] += rec;
            summary.kind_count[idx] += 1;
            if t.kind == ThingKind::Browser {
                summary.browser_records += t
                    .items
                    .iter()
                    .filter(|i| i.tier == disk_core::model::Tier::Erase)
                    .filter_map(|i| i.records)
                    .sum::<usize>();
            }
            if t.kind != ThingKind::App && t.kind != ThingKind::Browser {
                pending_reclaim += rec;
                pending_things.push(t);
            }
        }
        // Per-kind selected bytes using Planner to respect covered-item deduplication.
        // Fast-path when nothing is selected (0 clones); otherwise clone only things with selected items.
        if self.selection.is_empty() {
            summary.undecided = pending_reclaim;
        } else {
            for k in ThingKind::ALL {
                let subset: Vec<Thing> = things
                    .iter()
                    .filter(|t| {
                        t.kind == k && t.items.iter().any(|i| self.selection.contains(&i.id))
                    })
                    .cloned()
                    .collect();
                if !subset.is_empty() {
                    summary.selected_bytes[kind_idx(k)] =
                        Planner::plan(&subset, Some(&self.selection)).freed;
                }
            }
            let pending_owned: Vec<Thing> = pending_things
                .into_iter()
                .filter(|t| t.items.iter().any(|i| self.selection.contains(&i.id)))
                .cloned()
                .collect();
            let chosen = if pending_owned.is_empty() {
                0
            } else {
                Planner::plan(&pending_owned, Some(&self.selection)).freed
            };
            summary.undecided = pending_reclaim.saturating_sub(chosen);
        }
        self.summary = summary;
        self.report_revision = self.report_revision.wrapping_add(1);
    }

    pub fn plan(&self) -> Plan {
        self.summary.plan.clone()
    }

    pub fn kind_count(&self, kind: ThingKind) -> usize {
        self.summary.kind_count[kind_idx(kind)]
    }

    pub fn browser_records(&self) -> usize {
        self.summary.browser_records
    }

    pub fn plan_for(&self, disk: &ExternalDisk) -> Plan {
        Planner::plan(disk.things_slice(), Some(&self.selection))
    }

    /// What the Clean Up sheet shows and runs.
    pub fn clean_plan(&self, cx: &App) -> Plan {
        if let Some(items) = &self.clean_custom_items {
            let freed = items.iter().map(|i| i.estimate).sum();
            return Plan {
                items: items.clone(),
                freed,
            };
        }
        match &self.clean_disk {
            Some(d) => self.plan_for(d.read(cx)),
            None => self.plan(),
        }
    }

    pub fn disk_things(&self, cx: &App) -> Vec<Thing> {
        self.clean_disk
            .as_ref()
            .map(|d| d.read(cx).things())
            .unwrap_or_else(|| self.things())
    }

    /// `focus`: the item just added from elsewhere (the map), which the sheet scrolls to and marks.
    pub fn confirm_clean_up(
        &mut self,
        disk: Option<Entity<ExternalDisk>>,
        focus: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.clean_custom_items = None;
        self.clean_disk = disk;
        self.clean_focus = focus;
        self.confirming = true;
        cx.notify();
    }

    /// Opens the Clean Up confirmation sheet for the currently selected System Scan items.
    pub fn confirm_system_scan_clean(&mut self, cx: &mut Context<Self>) {
        let Some(report) = &self.system_scan else {
            return;
        };
        let items: Vec<ReclaimItem> = report
            .all_items()
            .into_iter()
            .filter(|i| self.system_scan_selection.contains(&i.id))
            .collect();
        if items.is_empty() {
            return;
        }
        self.clean_disk = None;
        self.clean_focus = None;
        self.clean_custom_items = Some(items);
        self.confirming = true;
        cx.notify();
    }

    /// Opens the Clean Up confirmation sheet for the currently selected AI Agent Sessions items.
    pub fn confirm_agent_sessions_clean(&mut self, cx: &mut Context<Self>) {
        let Some(report) = &self.agent_sessions else {
            return;
        };
        // Avoid cleaning both a whole session AND its inner `slim_item` at the same time.
        let mut items: Vec<ReclaimItem> = Vec::new();
        for e in &report.entries {
            if e.is_active {
                continue;
            }
            if self.agent_sessions_selection.contains(&e.item.id) {
                items.push(e.item.clone());
            } else if let Some(slim) = &e.slim_item
                && self.agent_sessions_selection.contains(&slim.id)
            {
                items.push(slim.clone());
            }
        }
        if items.is_empty() {
            return;
        }
        self.clean_disk = None;
        self.clean_focus = None;
        self.clean_custom_items = Some(items);
        self.confirming = true;
        cx.notify();
    }

    pub fn close_confirm(&mut self, cx: &mut Context<Self>) {
        self.confirming = false;
        self.clean_disk = None;
        self.clean_focus = None;
        self.clean_custom_items = None;
        cx.notify();
    }

    pub fn current_disk(&self, cx: &App) -> Option<Entity<ExternalDisk>> {
        match &self.page {
            Page::Disk(id) => self
                .externals
                .iter()
                .find(|d| d.read(cx).id == *id)
                .cloned(),
            _ => None,
        }
    }

    pub fn is_busy(&self) -> bool {
        self.phase != Phase::Idle
    }

    /// Keeps only the user's explicit selections that still exist across all disks.
    /// Nothing is preselected automatically on initial scan.
    pub fn reset_selection(&mut self, cx: &App) {
        let mut all: HashSet<String> = HashSet::new();
        let mut take = |items: &[ReclaimItem]| {
            for i in items {
                all.insert(i.id.clone());
            }
        };
        if let Some(r) = &self.base_report {
            for t in &r.things {
                take(&t.items);
            }
        }
        for d in &self.externals {
            for t in d.read(cx).things_slice() {
                take(&t.items);
            }
        }
        self.selection = self
            .user_on
            .iter()
            .filter(|id| !self.user_off.contains(id.as_str()) && all.contains(id.as_str()))
            .cloned()
            .collect();
        self.rebuild_summary();
    }

    pub fn selected_bytes(&self, kind: ThingKind) -> u64 {
        self.summary.selected_bytes[kind_idx(kind)]
    }

    pub fn reclaimable(&self, kind: ThingKind) -> u64 {
        self.summary.reclaimable[kind_idx(kind)]
    }

    pub fn occupied(&self, kind: ThingKind) -> u64 {
        self.summary.occupied[kind_idx(kind)]
    }

    /// Reclaimable but not selected: things waiting for the user's decision. Apps are left out:
    /// uninstalling every app is not a decision anyone is waiting to make. Browsers too: what
    /// they hold is about privacy more than space.
    pub fn undecided(&self) -> u64 {
        self.summary.undecided
    }

    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.set_page(Page::Settings, cx);
    }

    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::Settings {
            self.page = self.previous_page.clone();
            cx.notify();
        }
    }

    pub fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        if self.page == Page::Settings {
            self.close_settings(cx);
        } else {
            self.open_settings(cx);
        }
    }

    pub fn toggle(&mut self, item: &ReclaimItem, cx: &mut Context<Self>) {
        self.set_selected(
            std::slice::from_ref(&item.id),
            !self.selection.contains(&item.id),
            cx,
        );
    }

    pub fn set_selected(&mut self, ids: &[String], on: bool, cx: &mut Context<Self>) {
        if on {
            self.apply_selection_batch(ids, &[], cx);
        } else {
            self.apply_selection_batch(&[], ids, cx);
        }
    }

    /// Atomically ticks `select` and unticks `deselect` with a single summary rebuild.
    pub fn apply_selection_batch(
        &mut self,
        select: &[String],
        deselect: &[String],
        cx: &mut Context<Self>,
    ) {
        for id in select {
            self.selection.insert(id.clone());
            self.user_on.insert(id.clone());
            self.user_off.remove(id);
        }
        for id in deselect {
            self.selection.remove(id);
            self.user_off.insert(id.clone());
            self.user_on.remove(id);
        }
        self.rebuild_summary();
        cx.notify();
    }

    pub fn set_timeline_day(&mut self, day: Option<String>, cx: &mut Context<Self>) {
        self.timeline_day = day;
        self.load_day_detail();
        cx.notify();
    }

    /// The toolbar's Rescan: the disk or tool page on screen.
    pub fn rescan_current(&mut self, cx: &mut Context<Self>) {
        match &self.page {
            Page::StartupItems => self.refresh_startup_items(cx),
            Page::SystemScan => self.run_system_scan(cx),
            Page::AgentSessions => self.run_agent_sessions_scan(cx),
            _ => {
                if let Some(d) = self.current_disk(cx) {
                    self.scan_external(&d, true, cx);
                } else {
                    self.rescan(cx);
                }
            }
        }
    }

    // ---- startup items management

    pub fn startup_enabled_count(&self) -> usize {
        self.startup_groups
            .iter()
            .map(StartupGroup::enabled_count)
            .sum()
    }

    pub fn refresh_startup_items(&mut self, cx: &mut Context<Self>) {
        self.startup_error = None;
        if self.demo.is_some() {
            self.startup_groups = demo_startup_groups();
            self.startup_loading = false;
            cx.notify();
            return;
        }
        self.startup_loading = true;
        cx.notify();
        self.startup_task = Some(cx.spawn(async move |this, cx| {
            let groups = cx.background_spawn(async move { startup::scan() }).await;
            this.update(cx, |m, cx| {
                m.startup_groups = groups;
                m.startup_loading = false;
                cx.notify();
            })
            .ok();
        }));
    }

    pub fn toggle_startup_item(&mut self, item: StartupItem, on: bool, cx: &mut Context<Self>) {
        self.startup_error = None;
        if self.demo.is_some() {
            for g in &mut self.startup_groups {
                for it in &mut g.items {
                    if it.id == item.id {
                        it.enabled = on;
                    }
                }
            }
            cx.notify();
            return;
        }
        let id = item.id.clone();
        self.startup_busy_ids.insert(id.clone());
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_spawn(async move { startup::set_enabled(&item, on) })
                .await;
            this.update(cx, |m, cx| {
                m.startup_busy_ids.remove(&id);
                match res {
                    Ok(()) => {
                        for g in &mut m.startup_groups {
                            for it in &mut g.items {
                                if it.id == id {
                                    it.enabled = on;
                                }
                            }
                        }
                    }
                    Err(e) => {
                        m.startup_error = Some(e);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub fn toggle_startup_group(
        &mut self,
        items: Vec<StartupItem>,
        on: bool,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<StartupItem> = items.into_iter().filter(|i| i.enabled != on).collect();
        if targets.is_empty() {
            return;
        }
        self.startup_error = None;
        if self.demo.is_some() {
            let ids: HashSet<String> = targets.iter().map(|i| i.id.clone()).collect();
            for g in &mut self.startup_groups {
                for it in &mut g.items {
                    if ids.contains(&it.id) {
                        it.enabled = on;
                    }
                }
            }
            cx.notify();
            return;
        }
        let ids: Vec<String> = targets.iter().map(|i| i.id.clone()).collect();
        for id in &ids {
            self.startup_busy_ids.insert(id.clone());
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let results = cx
                .background_spawn(async move {
                    let mut out = Vec::new();
                    for item in targets {
                        let id = item.id.clone();
                        let r = startup::set_enabled(&item, on);
                        out.push((id, r));
                    }
                    out
                })
                .await;
            this.update(cx, |m, cx| {
                for id in &ids {
                    m.startup_busy_ids.remove(id);
                }
                let mut first_err: Option<String> = None;
                for (id, res) in results {
                    match res {
                        Ok(()) => {
                            for g in &mut m.startup_groups {
                                for it in &mut g.items {
                                    if it.id == id {
                                        it.enabled = on;
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e);
                            }
                        }
                    }
                }
                m.startup_error = first_err;
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---- structured system junk scan

    pub fn system_scan_reclaimable(&self) -> u64 {
        self.system_scan
            .as_ref()
            .map_or(0, SystemScanReport::total_bytes)
    }

    pub fn apply_system_scan_selection(
        &mut self,
        select: &[String],
        deselect: &[String],
        cx: &mut Context<Self>,
    ) {
        for id in select {
            self.system_scan_selection.insert(id.clone());
        }
        for id in deselect {
            self.system_scan_selection.remove(id);
        }
        cx.notify();
    }

    pub fn run_system_scan(&mut self, cx: &mut Context<Self>) {
        if self.demo.is_some() {
            let report = demo_system_scan();
            self.system_scan_selection.clear();
            self.system_scan = Some(report);
            self.system_scan_loading = false;
            cx.notify();
            return;
        }
        self.system_scan_loading = true;
        cx.notify();
        let tree = self.tree.clone();
        self.system_scan_task = Some(cx.spawn(async move |this, cx| {
            let report = cx
                .background_spawn(async move { system_scan::scan(tree.as_deref()) })
                .await;
            this.update(cx, |m, cx| {
                m.system_scan_selection.clear();
                m.system_scan = Some(report);
                m.system_scan_loading = false;
                cx.notify();
            })
            .ok();
        }));
    }

    // ---- AI Agent sessions organizer

    pub fn agent_sessions_reclaimable(&self) -> u64 {
        self.agent_sessions
            .as_ref()
            .map_or(0, AgentSessionsReport::total_bytes)
    }

    pub fn apply_agent_sessions_selection(
        &mut self,
        select: &[String],
        deselect: &[String],
        cx: &mut Context<Self>,
    ) {
        for id in select {
            self.agent_sessions_selection.insert(id.clone());
        }
        for id in deselect {
            self.agent_sessions_selection.remove(id);
        }
        cx.notify();
    }

    pub fn run_agent_sessions_scan(&mut self, cx: &mut Context<Self>) {
        if self.demo.is_some() {
            let report = demo_agent_sessions();
            self.agent_sessions_selection.clear();
            self.agent_sessions = Some(report);
            self.agent_sessions_loading = false;
            cx.notify();
            return;
        }
        self.agent_sessions_loading = true;
        cx.notify();
        let tree = self.tree.clone();
        self.agent_sessions_task = Some(cx.spawn(async move |this, cx| {
            let report = cx
                .background_spawn(async move { agent_sessions::scan(tree.as_deref()) })
                .await;
            this.update(cx, |m, cx| {
                m.agent_sessions_selection.clear();
                m.agent_sessions = Some(report);
                m.agent_sessions_loading = false;
                cx.notify();
            })
            .ok();
        }));
    }

    /// The answer to the message box on screen.
    pub fn answer_alert(&mut self, button: usize, cx: &mut Context<Self>) {
        let action = self
            .alert
            .take()
            .and_then(|a| a.buttons.get(button).map(|b| b.action.clone()));
        match action {
            Some(AlertAction::OpenUrl(url)) => crate::platform::open_url(&url),
            Some(AlertAction::Update) => {
                if let Some(u) = &self.updater {
                    let u = u.clone();
                    u.update(cx, |u, cx| u.update(cx));
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// The answer to "force quit this program?".
    pub fn answer_force_quit(&mut self, yes: bool, cx: &mut Context<Self>) {
        if let Some(tx) = self.force_quit_answer.take() {
            let _ = tx.send(yes);
        }
        self.force_quit = None;
        cx.notify();
    }

    /// Refreshes localized model strings (reports, demo fixtures, system scan, startup groups,
    /// timeline details) immediately after the user switches display language in Settings.
    pub fn on_language_changed(&mut self, cx: &mut Context<Self>) {
        self.day_details.clear();
        if self.demo.is_some() {
            let saved_page = self.page.clone();
            let had_startup = !self.startup_groups.is_empty();
            let had_sys_scan = self.system_scan.is_some();
            let had_agent_sessions = self.agent_sessions.is_some();
            self.start_demo(cx);
            self.page = saved_page;
            if had_startup {
                self.startup_groups = demo_startup_groups();
            }
            if had_sys_scan {
                let report = demo_system_scan();
                self.system_scan_selection.clear();
                self.system_scan = Some(report);
            }
            if had_agent_sessions {
                let report = demo_agent_sessions();
                self.agent_sessions_selection.clear();
                self.agent_sessions = Some(report);
            }
            cx.notify();
            return;
        }
        self.load_day_detail();
        if self.tree.is_some() && !self.is_busy() {
            self.scan_task = Some(cx.spawn(async move |this, cx| {
                Self::recognize_on(this, cx, true).await;
            }));
        }
        if self.system_scan.is_some() && !self.system_scan_loading {
            self.run_system_scan(cx);
        }
        if self.agent_sessions.is_some() && !self.agent_sessions_loading {
            self.run_agent_sessions_scan(cx);
        }
        if !self.startup_groups.is_empty() && !self.startup_loading {
            self.refresh_startup_items(cx);
        }
        self.report_revision = self.report_revision.wrapping_add(1);
        cx.notify();
    }

    pub fn set_show_disk_map(&mut self, on: bool, cx: &mut Context<Self>) {
        self.show_disk_map = on;
        cx.notify();
    }

    fn load_day_detail(&mut self) {
        let day = self
            .timeline_day
            .clone()
            .or_else(|| self.history.iter().map(|h| h.day.clone()).max());
        let Some(day) = day else {
            self.day_detail = None;
            return;
        };
        if let Some(cached) = self.day_details.get(&day) {
            self.day_detail = Some(cached.clone());
            return;
        }
        let detail = match &self.demo {
            Some(d) => rs::detail_from_rows(&day, d.thing_history.clone()),
            None => rs::detail(&day),
        };
        if self.day_details.len() >= 64 {
            self.day_details.clear();
        }
        self.day_details.insert(day, detail.clone());
        self.day_detail = Some(detail);
    }

    fn measure_folders(&mut self) {
        if let Some(demo) = &self.demo {
            self.user_files = demo.user_files;
            self.applications = demo.applications;
            return;
        }
        let Some(tree) = &self.tree else { return };
        let h = paths::home_dir();
        let dirs: Vec<String> = [
            "Documents",
            "Desktop",
            "Downloads",
            "Pictures",
            "Movies",
            "Music",
        ]
        .iter()
        .map(|d| format!("{h}/{d}"))
        .collect();
        let mut total: u64 = 0;
        for d in &dirs {
            total += tree.find(d).map(|n| tree.size(n)).unwrap_or(0);
        }
        for t in self
            .things_slice()
            .iter()
            .filter(|t| t.kind != ThingKind::System && t.kind != ThingKind::AppData)
        {
            if let Some(p) = &t.path
                && dirs.iter().any(|d| p.starts_with(&format!("{d}/")))
            {
                total -= total.min(t.bytes);
            }
        }
        self.user_files = total;
        self.applications = tree
            .find("/Applications")
            .map(|n| tree.size(n))
            .unwrap_or(0);
    }

    pub fn new(_cx: &mut Context<Self>) -> AppModel {
        AppModel {
            report: None,
            report_revision: 0,
            tree: None,
            tree_revision: 0,
            volume: VolumeInfo::of(firmlinks::DATA_ROOT),
            selection: HashSet::new(),
            phase: Phase::Idle,
            page: Page::Section(Section::Overview),
            externals: Vec::new(),
            clean_disk: None,
            show_disk_map: false,
            clean_run: None,
            clean_run_settled: false,
            history: Vec::new(),
            timeline_day: None,
            day_detail: None,
            user_files: 0,
            applications: 0,
            confirming: false,
            clean_focus: None,
            scan_started: None,
            live_state: LiveState::Off,
            has_full_disk_access: privacy::has_full_disk_access(),
            refreshing: false,
            last_change: None,
            alert: None,
            force_quit: None,
            updater: None,
            helper: None,
            previous_page: Page::Section(Section::Overview),
            startup_groups: Vec::new(),
            startup_loading: false,
            startup_busy_ids: HashSet::new(),
            startup_error: None,
            system_scan: None,
            system_scan_loading: false,
            system_scan_selection: HashSet::new(),
            agent_sessions: None,
            agent_sessions_loading: false,
            agent_sessions_selection: HashSet::new(),
            clean_custom_items: None,
            demo: None,
            base_report: None,
            baseline: HashMap::new(),
            summary: CachedSummary::default(),
            day_details: HashMap::new(),
            user_on: HashSet::new(),
            user_off: HashSet::new(),
            cleaned: None,
            live: None,
            live_stop: Arc::new(AtomicBool::new(false)),
            wake_tx: None,
            live_task: None,
            last_save: now(),
            dirty: false,
            changed_since_recognition: 0,
            unshown_delta: 0,
            last_redraw: now(),
            scan_task: None,
            scan_cancel: None,
            clean_task: None,
            external_watch_task: None,
            external_scan_tasks: HashMap::new(),
            startup_task: None,
            system_scan_task: None,
            agent_sessions_task: None,
            snapshot_task: None,
            force_quit_answer: None,
            recognize_again: None,
            clean_cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    // ---- loading

    pub fn start(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Loading;
        cx.notify();
        let history = cx.background_spawn(async move { rs::history() });
        let loaded = cx.background_spawn(async move {
            (
                rs::load(&rs::report_path()),
                rs::load_index(&rs::index_path()),
            )
        });
        let task = cx.spawn(async move |this, cx| {
            let (report, tree) = loaded.await;
            let history = history.await;
            let resumed = this
                .update(cx, |m, cx| {
                    m.history = history;
                    m.load_day_detail();
                    match tree {
                        Some(tree) if LiveIndex::can_resume(&tree) => {
                            m.tree = Some(Arc::new(tree));
                            if let Some(report) = report {
                                m.set_report(report, cx);
                            }
                            m.phase = Phase::Idle;
                            cx.notify();
                            true
                        }
                        tree => {
                            if let Some(report) = report {
                                m.set_report(report, cx);
                            }
                            m.tree = tree.map(Arc::new);
                            false
                        }
                    }
                })
                .unwrap_or(false);
            if resumed {
                // Catch up on what changed while the app was closed; the loop recognizes afterwards.
                this.update(cx, |m, cx| {
                    let since = m.tree.as_ref().map(|t| t.event_id()).unwrap_or(0);
                    m.start_live(since, cx);
                })
                .ok();
            } else {
                // No resumable index: one full scan.
                this.update(cx, |m, cx| m.rescan(cx)).ok();
            }
        });
        self.scan_task = Some(task);
        // Screenshot runs never read other disks.
        if !privacy::ALWAYS_SKIP.load(Ordering::Relaxed) {
            self.refresh_externals(cx);
            self.external_watch_task = Some(crate::platform::watch_external_disks(cx));
        }
    }

    /// Shows made-up data instead of the disk. Rescans, saving and Clean Up are off.
    pub fn start_demo(&mut self, cx: &mut Context<Self>) {
        let d = crate::demo::DemoData::make(now());
        self.volume = d.volume.clone();
        self.tree = d.tree.clone();
        self.history = d.history.clone();
        self.has_full_disk_access = true;
        let disk = cx.new(|_| ExternalDisk::new(d.external.volume.clone()));
        disk.update(cx, |disk, _| {
            disk.report = Some(d.external.report.clone());
            disk.tree = d.external.tree.clone();
        });
        self.externals = vec![disk];
        let report = d.report.clone();
        self.demo = Some(Arc::new(d));
        self.set_report(report, cx);
        self.live_state = LiveState::Live;
        self.phase = Phase::Idle;
        cx.notify();
    }

    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        if self.demo.is_some() {
            return;
        }
        // Cancel any in-flight full-disk scan so Cmd-R never runs two scans concurrently.
        if let Some(prev) = self.scan_cancel.take() {
            prev.cancel();
        }
        self.stop_live(cx);
        self.scan_started = Some(now());
        self.phase = Phase::Scanning { files: 0, bytes: 0 };
        let cancel = Cancellation::new();
        self.scan_cancel = Some(cancel.clone());
        let progress: Relay<disk_core::fastscan::ScanProgress> = relay();
        let poll = {
            let progress = Arc::clone(&progress);
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(120))
                        .await;
                    let tick = progress.lock().expect("relay").take();
                    if this
                        .update(cx, |m, cx| {
                            if let (Phase::Scanning { .. }, Some(p)) = (&m.phase, tick) {
                                m.phase = Phase::Scanning {
                                    files: p.files,
                                    bytes: p.bytes,
                                };
                                cx.notify();
                            }
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            })
        };
        // Changes made while scanning are replayed from here afterwards.
        let start_id = DiskWatcher::current_event_id();
        let options = ScanOptions {
            skip: privacy::roots_to_skip(),
            ..ScanOptions::default()
        };
        let scan = cx.background_spawn(async move {
            ScanTree::scan(
                &[firmlinks::DATA_ROOT.to_string()],
                None,
                &options,
                Some(&cancel),
                Some(Box::new(move |prog| {
                    *progress.lock().expect("relay") = Some(prog)
                })),
            )
        });
        let task = cx.spawn(async move |this, cx| {
            let tree = scan.await;
            drop(poll);
            let Some(tree) = tree else {
                this.update(cx, |m, cx| {
                    m.scan_cancel = None;
                    m.phase = Phase::Idle;
                    cx.notify();
                })
                .ok();
                return;
            };
            LiveIndex::stamp(&tree, start_id);
            let tree = cx
                .background_spawn(async move {
                    let _ = rs::save_index(&tree, &rs::index_path());
                    tree
                })
                .await;
            this.update(cx, |m, cx| {
                m.scan_cancel = None;
                m.last_save = now();
                m.tree = Some(Arc::new(tree));
                m.tree_revision += 1;
                cx.notify();
            })
            .ok();
            Self::recognize_on(this.clone(), cx, false).await;
            this.update(cx, |m, cx| m.start_live(start_id, cx)).ok();
        });
        self.scan_task = Some(task);
        cx.notify();
    }

    /// Runs the recognizers over the current index. Callers make sure nothing changes the tree
    /// meanwhile. `background`: the app keeps showing the old report meanwhile.
    async fn recognize_on(this: WeakEntity<Self>, cx: &mut AsyncApp, background: bool) {
        let started = now();
        let tree = this.read_with(cx, |m, _| m.tree.clone()).ok().flatten();
        let Some(tree) = tree else { return };
        let shown = this
            .update(cx, |m, cx| {
                if background {
                    m.refreshing = true;
                } else {
                    m.phase = Phase::Recognizing(fmtx::l(
                        "正在识别项目、渲染帧和缓存…",
                        "Recognizing projects, frames and caches…",
                    ));
                }
                cx.notify();
            })
            .is_ok();
        if !shown {
            return;
        }
        let messages: Relay<String> = relay();
        let run = {
            let messages = Arc::clone(&messages);
            let tree = Arc::clone(&tree);
            cx.background_spawn(async move {
                let skip = privacy::roots_to_skip();
                let report = recognizers::recognize::all(&tree, 30, &skip, &|m: &str| {
                    *messages.lock().expect("relay") = Some(m.to_string());
                });
                rs::write_history(&report);
                report
            })
        };
        let mut run = Box::pin(run);
        let report = loop {
            let tick = Box::pin(cx.background_executor().timer(Duration::from_millis(150)));
            match futures::future::select(run.as_mut(), tick).await {
                futures::future::Either::Left((report, _)) => break report,
                // The log line on screen follows what the recognizers say.
                futures::future::Either::Right(((), _)) => {
                    let line = messages.lock().expect("relay").take();
                    this.update(cx, |m, cx| {
                        if let (Phase::Recognizing(_), Some(line)) = (&m.phase, line) {
                            m.phase = Phase::Recognizing(line);
                            cx.notify();
                        }
                    })
                    .ok();
                }
            }
        };
        let history = cx.background_spawn(async move { rs::history() });
        let saved = this
            .update(cx, |m, cx| {
                let mut report = report;
                // Items cleaned while this ran are gone, whatever the older index said.
                if let Some((_, ids)) = m.cleaned.clone().filter(|c| c.0 > started) {
                    for t in report.things.iter_mut() {
                        t.items.retain(|i| !ids.contains(&i.id));
                    }
                }
                m.set_report(report, cx);
                m.changed_since_recognition = 0;
                if background {
                    m.refreshing = false;
                } else {
                    m.phase = Phase::Idle;
                }
                cx.notify();
                m.base_report.clone()
            })
            .ok()
            .flatten();
        if let Some(saved) = saved {
            cx.background_spawn(async move { rs::save(&saved, &rs::report_path()) })
                .await;
        }
        // Today's row of a thing changes with every recognition.
        let history = history.await;
        this.update(cx, |m, cx| {
            m.history = history;
            m.day_details.clear();
            m.load_day_detail();
            cx.notify();
        })
        .ok();
    }

    /// Takes a fresh recognition result and remembers the index sizes it was based on.
    fn set_report(&mut self, r: Report, cx: &mut Context<Self>) {
        self.baseline.clear();
        if let Some(tree) = &self.tree {
            for t in &r.things {
                if let (Some(_), Some(n)) = (&t.path, t.path.as_ref().and_then(|p| tree.find(p))) {
                    self.baseline.insert(t.id.clone(), tree.size(n));
                }
                for i in &t.items {
                    if let (Some(_), Some(n)) =
                        (&i.path, i.path.as_ref().and_then(|p| tree.find(p)))
                    {
                        self.baseline.insert(i.id.clone(), tree.size(n));
                    }
                }
            }
        }
        self.base_report = Some(r);
        self.refresh_derived(cx);
        self.reset_selection(cx);
    }

    /// Brings sizes up to date from the index without running the recognizers: things that are
    /// gone disappear, things that grew or shrank show it.
    pub fn refresh_derived(&mut self, cx: &App) {
        let Some(mut r) = self.base_report.clone() else {
            self.report = None;
            return;
        };
        if let Some(tree) = &self.tree {
            let mut things = Vec::new();
            for mut t in r.things.drain(..) {
                let had_items = !t.items.is_empty();
                let mut items = Vec::new();
                for item in t.items.drain(..) {
                    let Some(p) = &item.path else {
                        items.push(item);
                        continue;
                    };
                    // Gone from the index: gone. An app outside the index (demo mode) was never in it.
                    let Some(n) = tree.find(p) else {
                        if item.app.is_some() && !self.baseline.contains_key(&item.id) {
                            items.push(item);
                        }
                        continue;
                    };
                    // An app's item counts its data too, not just the bundle at its path.
                    let Some(old) = self.baseline.get(&item.id).copied().filter(|o| *o > 0) else {
                        items.push(item);
                        continue;
                    };
                    if item.app.is_some() {
                        items.push(item);
                        continue;
                    }
                    let size_now = tree.size(n);
                    let mut i = item;
                    if size_now != old {
                        i.bytes = size_now;
                        i.estimate =
                            size_now.min((i.estimate as f64 * size_now as f64 / old as f64) as u64);
                    }
                    items.push(i);
                }
                t.items = items;
                if had_items
                    && t.items.is_empty()
                    && t.kind != ThingKind::System
                    && t.kind != ThingKind::AppData
                {
                    continue;
                }
                // A list of files (large files) is as big as the files still in it.
                if t.kind == ThingKind::LargeFile {
                    t.bytes = t.items.iter().map(|i| i.bytes).sum();
                }
                if let (Some(p), Some(old)) = (t.path.clone(), self.baseline.get(&t.id).copied()) {
                    let Some(n) = tree.find(&p) else {
                        if t.kind == ThingKind::System || t.kind == ThingKind::AppData {
                            things.push(t);
                        }
                        continue;
                    };
                    let size_now = tree.size(n);
                    t.bytes = if size_now >= old {
                        t.bytes + (size_now - old)
                    } else {
                        t.bytes - t.bytes.min(old - size_now)
                    };
                }
                things.push(t);
            }
            r.things = things;
            r.scanned = tree.unique_total();
        }
        let mut ids: HashSet<String> = r
            .things
            .iter()
            .flat_map(|t| t.items.iter().map(|i| i.id.clone()))
            .collect();
        for d in &self.externals {
            ids.extend(
                d.read(cx)
                    .things_slice()
                    .iter()
                    .flat_map(|t| t.items.iter().map(|i| i.id.clone())),
            );
        }
        if !self.selection.is_subset(&ids) {
            self.selection.retain(|id| ids.contains(id));
        }
        self.report = Some(r);
        self.measure_folders();
        self.rebuild_summary();
    }

    // ---- live updates

    fn wake(&self) {
        if let Some(tx) = &self.wake_tx {
            let _ = tx.unbounded_send(());
        }
    }

    fn start_live(&mut self, since: u64, cx: &mut Context<Self>) {
        if self.live.is_some() || self.tree.is_none() {
            return;
        }
        let mut live = LiveIndex::new(since);
        live.skip = privacy::roots_to_skip();
        self.has_full_disk_access = privacy::has_full_disk_access();
        let (tx, rx) = futures::channel::mpsc::unbounded::<()>();
        self.wake_tx = Some(tx.clone());
        live.watcher.set_on_events(Box::new(move || {
            let _ = tx.unbounded_send(());
        }));
        if !live.watcher.start() {
            self.wake_tx = None;
            self.live_state = LiveState::Off;
            return;
        }
        self.live = Some(Arc::new(Mutex::new(live)));
        self.live_state = if since == 0 {
            LiveState::Live
        } else {
            LiveState::CatchingUp
        };
        let stop = Arc::new(AtomicBool::new(false));
        self.live_stop = Arc::clone(&stop);
        self.live_task =
            Some(cx.spawn(async move |this, cx| Self::live_loop(this, cx, rx, stop).await));
        self.wake();
        cx.notify();
    }

    fn stop_live(&mut self, cx: &mut Context<Self>) {
        self.live_stop.store(true, Ordering::Relaxed);
        self.wake();
        self.live_task = None;
        self.wake_tx = None;
        if let Some(live) = self.live.take()
            && let Ok(mut live) = live.lock()
        {
            live.watcher.stop();
        }
        self.live_state = LiveState::Off;
        cx.notify();
    }

    /// Wake up on events, and every half minute for put-off work and the volume numbers.
    async fn live_loop(
        this: WeakEntity<Self>,
        cx: &mut AsyncApp,
        mut rx: UnboundedReceiver<()>,
        stop: Arc<AtomicBool>,
    ) {
        let mut first = true;
        while !stop.load(Ordering::Relaxed) {
            let tick = cx.background_executor().timer(Duration::from_secs(30));
            if matches!(
                futures::future::select(rx.next(), tick).await,
                futures::future::Either::Right(_)
            ) {
                // The timer went off: nothing to drain.
            }
            if stop.load(Ordering::Relaxed) {
                return;
            }
            // Let a burst of changes settle into one batch, then coalesce all queued wakeups.
            if !first {
                cx.background_executor()
                    .timer(Duration::from_millis(1200))
                    .await;
            }
            while rx.try_recv().is_ok() {}
            first = false;
            if stop.load(Ordering::Relaxed) {
                return;
            }
            Self::step(this.clone(), cx).await;
            // Drain any additional wakeups emitted while `step` was running.
            while rx.try_recv().is_ok() {}
        }
    }

    async fn step(this: WeakEntity<Self>, cx: &mut AsyncApp) {
        let held = this
            .read_with(cx, |m, _| {
                (m.live.clone(), m.tree.clone(), m.has_full_disk_access)
            })
            .ok();
        let Some((Some(live), Some(tree), had_fda)) = held else {
            return;
        };
        // Each step reads, then changes, the tree on a background thread; the loop runs one at a time.
        let (l, t) = (Arc::clone(&live), Arc::clone(&tree));
        let plan = cx
            .background_spawn(async move {
                l.lock()
                    .expect("live index lock")
                    .prepare(&t, Mode::Live, now())
            })
            .await;
        if let Some(_why) = plan.rescan_all.clone() {
            this.update(cx, |m, cx| m.rescan(cx)).ok();
            return;
        }
        let (l, t) = (Arc::clone(&live), Arc::clone(&tree));
        let applied = cx.background_spawn(async move {
            let mut live = l.lock().expect("live index lock");
            let out = live.perform(&plan);
            if out.failed {
                return None;
            }
            let slow = out.slow.clone();
            let summary = live.apply(&t, &out, now());
            let deferred = out.deferred().len();
            let stale = live.stale_count();
            let caught_up = live.watcher.caught_up();
            let pending = live.watcher.pending_count();
            drop(live);
            // Run FDA check & VolumeInfo statfs off the UI main thread.
            let gained_fda = !had_fda && privacy::has_full_disk_access();
            let volume = VolumeInfo::of(firmlinks::DATA_ROOT);
            Some((
                summary, deferred, stale, caught_up, pending, slow, gained_fda, volume,
            ))
        });
        let Some((summary, _deferred, _stale, caught_up, pending, _slow, gained_fda, v)) =
            applied.await
        else {
            this.update(cx, |m, cx| m.rescan(cx)).ok();
            return;
        };

        this.update(cx, |m, cx| {
            let mut ui_changed = false;
            if summary.changed > 0 {
                m.dirty = true;
            }
            if summary.delta != 0 {
                m.last_change = Some(now());
                m.changed_since_recognition = m
                    .changed_since_recognition
                    .saturating_add(summary.delta.unsigned_abs());
                m.unshown_delta += summary.delta;
            }
            // Background churn (logs, caches) moves sizes by kilobytes all the time; redraw only when it shows.
            if m.unshown_delta.unsigned_abs() >= 1_000_000
                || (m.unshown_delta != 0 && now() - m.last_redraw > 15.0)
            {
                m.unshown_delta = 0;
                m.last_redraw = now();
                m.tree_revision += 1;
                m.refresh_derived(cx);
                ui_changed = true;
            }
            // Access granted in System Settings: scan again to count what was left out.
            if !m.has_full_disk_access && gained_fda {
                m.has_full_disk_access = true;
                let externals = m.externals.clone();
                m.rescan(cx);
                for d in externals {
                    m.scan_external(&d, false, cx);
                }
                return;
            }
            if v.free.abs_diff(m.volume.free) >= 10_000_000 || v.total != m.volume.total {
                m.volume = v;
                ui_changed = true;
            }
            if m.live_state == LiveState::CatchingUp && caught_up && pending == 0 {
                m.live_state = LiveState::Live;
                ui_changed = true;
                // Back after a while, or in another language: recognize again with what changed meanwhile.
                let again = match &m.base_report {
                    Some(r) => {
                        now() - r.created_at > 600.0
                            || m.changed_since_recognition >= 50_000_000
                            || r.language.as_deref() != Some(fmtx::language())
                    }
                    None => true,
                };
                if again {
                    // In the background when there is a report to keep showing; otherwise up front.
                    m.recognize_again = Some(if m.base_report.is_some() { 1 } else { 0 });
                }
            }
            if ui_changed {
                cx.notify();
            }
        })
        .ok();
        // Recognition and saving take seconds: they follow the step, not inside it.
        let next = this
            .update(cx, |m, _| m.recognize_again.take())
            .ok()
            .flatten();
        match next {
            Some(background) => Self::recognize_on(this.clone(), cx, background != 0).await,
            None => Self::maybe_recognize(this.clone(), cx).await,
        }
        Self::maybe_save(this.clone(), cx).await;
    }

    /// Recognizers take seconds, so they run again only when enough has changed.
    async fn maybe_recognize(this: WeakEntity<Self>, cx: &mut AsyncApp) {
        let go = this
            .read_with(cx, |m, _| {
                let Some(r) = &m.base_report else {
                    return false;
                };
                if m.live_state != LiveState::Live || m.phase != Phase::Idle {
                    return false;
                }
                let age = now() - r.created_at;
                let quiet = m.last_change.is_none_or(|c| now() - c > 5.0);
                (m.changed_since_recognition >= 1_000_000_000 && age > 120.0 && quiet)
                    || (m.changed_since_recognition >= 50_000_000 && age > 1800.0)
            })
            .unwrap_or(false);
        if go {
            Self::recognize_on(this, cx, true).await;
        }
    }

    async fn maybe_save(this: WeakEntity<Self>, cx: &mut AsyncApp) {
        let work = this
            .update(cx, |m, _| {
                let tree = m.tree.clone()?;
                let need_compact = tree.detached_count() >= 20_000;
                let need_save = m.dirty && now() - m.last_save > 600.0;
                if !need_save && !need_compact {
                    return None;
                }
                if need_save {
                    m.last_save = now();
                    m.dirty = false;
                }
                Some((tree, need_save, need_compact))
            })
            .ok()
            .flatten();
        if let Some((tree, need_save, need_compact)) = work {
            let compacted = cx
                .background_spawn(async move {
                    if need_compact {
                        let c = tree.compact();
                        if need_save {
                            let _ = rs::save_index(&c, &rs::index_path());
                        }
                        Some(Arc::new(c))
                    } else {
                        let _ = rs::save_index(&tree, &rs::index_path());
                        None
                    }
                })
                .await;
            if let Some(c) = compacted {
                this.update(cx, |m, cx| {
                    // Reset LiveIndex per-node maps because `compact()` renumbers every NodeID.
                    if let Some(live) = &m.live
                        && let Ok(mut guard) = live.lock()
                    {
                        guard.reset_after_compact();
                    }
                    m.tree = Some(c);
                    m.tree_revision += 1;
                    cx.notify();
                })
                .ok();
            }
        }
    }

    /// Called when the app quits: the next launch catches up from here.
    pub fn save_now(&mut self) {
        if self.demo.is_some() || self.live_state == LiveState::Off {
            return;
        }
        if let Some(tree) = &self.tree {
            let _ = rs::save_index(tree, &rs::index_path());
        }
        self.dirty = false;
    }
}

// ---- external disks

impl AppModel {
    /// Follows disks being plugged in and out. Listing volumes reads no folder contents.
    pub fn refresh_externals(&mut self, cx: &mut Context<Self>) {
        let mounted = disk_core::volume::external_volumes();
        self.apply_external_volumes(mounted, cx);
    }

    /// Reconciles mounted external volumes fetched on a background thread.
    /// Diffs against existing volumes so idle polling triggers zero redraws or summary rebuilds.
    pub fn apply_external_volumes(
        &mut self,
        mounted: Vec<disk_core::volume::ExternalVolume>,
        cx: &mut Context<Self>,
    ) {
        let ids: HashSet<String> = mounted.iter().map(|v| v.uuid.clone()).collect();
        let mut topology_changed = false;
        let mut any_changed = false;

        if let Page::Disk(id) = &self.page
            && !ids.contains(id)
        {
            self.page = Page::Section(Section::Overview);
            any_changed = true;
        }
        // Release `clean_disk` if its volume was ejected so its ScanTree is not pinned in RAM.
        if let Some(cd) = &self.clean_disk
            && !ids.contains(&cd.read(cx).id)
        {
            self.clean_disk = None;
        }
        // Cancel background scans for ejected disks before dropping their handles.
        let prev_len = self.externals.len();
        for d in &self.externals {
            let disk = d.read(cx);
            if !ids.contains(&disk.id)
                && let Some(cancel) = &disk.cancel_scan
            {
                cancel.cancel();
            }
        }
        self.externals.retain(|d| ids.contains(&d.read(cx).id));
        self.external_scan_tasks.retain(|id, _| ids.contains(id));
        if self.externals.len() != prev_len {
            topology_changed = true;
            any_changed = true;
        }

        let mut added = Vec::new();
        for v in mounted {
            let known = self
                .externals
                .iter()
                .find(|d| d.read(cx).id == v.uuid)
                .cloned();
            if let Some(d) = known {
                let (renamed, vol_changed) = {
                    let cur = &d.read(cx).volume;
                    let renamed = cur.path != v.path;
                    let vol_changed = renamed
                        || cur.name != v.name
                        || cur.total != v.total
                        || cur.free.abs_diff(v.free) >= 1_000_000;
                    (renamed, vol_changed)
                };
                if vol_changed {
                    d.update(cx, |disk, cx| {
                        disk.volume = v.clone();
                        cx.notify();
                    });
                    any_changed = true;
                }
                // Renamed: every saved path points at the old mount point.
                if renamed && privacy::has_full_disk_access() {
                    self.scan_external(&d, false, cx);
                }
                continue;
            }
            let d = cx.new(|_| ExternalDisk::new(v));
            self.externals.push(d.clone());
            added.push(d);
            topology_changed = true;
            any_changed = true;
        }
        if !any_changed {
            return;
        }
        if topology_changed {
            self.externals.sort_by(|a, b| {
                a.read(cx)
                    .volume
                    .name
                    .to_lowercase()
                    .cmp(&b.read(cx).volume.name.to_lowercase())
            });
            for d in added {
                self.load_external(&d, cx);
            }
            self.reset_selection(cx);
        }
        cx.notify();
    }

    /// Shows what the last scan found right away, then scans again. Without Full Disk Access
    /// macOS would ask before the disk is read, so that waits for the user.
    fn load_external(&mut self, d: &Entity<ExternalDisk>, cx: &mut Context<Self>) {
        let disk_id = d.read(cx).id.clone();
        let (index, report_url) = (d.read(cx).index_path(), d.read(cx).report_path());
        let loaded =
            cx.background_spawn(async move { (rs::load_index(&index), rs::load(&report_url)) });
        let d = d.downgrade();
        let task = cx.spawn(async move |this, cx| {
            let (tree, report) = loaded.await;
            let fresh = d
                .update(cx, |disk, cx| {
                    if disk.tree.is_none() && disk.report.is_none() {
                        disk.tree = tree.map(Arc::new);
                        disk.report = report;
                        disk.tree_revision += 1;
                        cx.notify();
                        return true;
                    }
                    false
                })
                .unwrap_or(false);
            if !fresh {
                return;
            }
            this.update(cx, |m, cx| m.reset_selection(cx)).ok();
            if privacy::has_full_disk_access() {
                let Some(disk) = d.upgrade() else { return };
                this.update(cx, |m, cx| m.scan_external(&disk, false, cx))
                    .ok();
            }
        });
        self.external_scan_tasks.insert(disk_id, task);
    }

    /// Scans an external disk and recognizes what is on it. `interactive`: the user asked, so full speed.
    pub fn scan_external(
        &mut self,
        d: &Entity<ExternalDisk>,
        interactive: bool,
        cx: &mut Context<Self>,
    ) {
        if self.demo.is_some() || d.read(cx).is_busy() || !self.externals.contains(d) {
            return;
        }
        let path = d.read(cx).volume.path.clone();
        d.update(cx, |disk, cx| {
            disk.scanned_files = 0;
            disk.scan_progress = ScanNumbers::default();
            disk.phase = Phase::Scanning { files: 0, bytes: 0 };
            cx.notify();
        });
        let progress: Relay<disk_core::fastscan::ScanProgress> = relay();
        let cancel = Cancellation::new();
        d.update(cx, |disk, _| disk.cancel_scan = Some(cancel.clone()));
        let poll = {
            let progress = Arc::clone(&progress);
            let d = d.downgrade();
            cx.spawn(async move |_this, cx| {
                loop {
                    cx.background_executor()
                        .timer(Duration::from_millis(150))
                        .await;
                    let tick = progress.lock().expect("relay").take().map(|p| p.files);
                    if tick.is_none() {
                        continue;
                    }
                    if d.update(cx, |disk, cx| {
                        disk.scanned_files = tick.unwrap_or(0);
                        cx.notify();
                    })
                    .is_err()
                    {
                        return;
                    }
                }
            })
        };
        let options = ScanOptions {
            background: !interactive,
            ..ScanOptions::default()
        };
        let scanning = cx.background_spawn(async move {
            ScanTree::scan(
                &[path],
                None,
                &options,
                Some(&cancel),
                Some(Box::new(move |prog| {
                    *progress.lock().expect("relay") = Some(prog)
                })),
            )
        });
        let disk_id = d.read(cx).id.clone();
        let d = d.clone();
        let task = cx.spawn(async move |this, cx| {
            let tree = scanning.await;
            drop(poll);
            d.update(cx, |disk, _| disk.cancel_scan = None);
            // Ejected or unplugged meanwhile: what was read is incomplete.
            let Some(tree) = tree else {
                d.update(cx, |disk, cx| {
                    disk.phase = Phase::Idle;
                    cx.notify();
                });
                return;
            };
            let index = Some(d.read_with(cx, |disk, _| disk.index_path()));
            let volume = d.read_with(cx, |disk, _| disk.volume.clone());
            let tree = cx.background_spawn(async move {
                if let Some(index) = index {
                    let _ = rs::save_index(&tree, &index);
                }
                tree
            });
            let tree = Arc::new(tree.await);
            let text = fmtx::l(
                "正在识别项目和渲染帧…",
                "Recognizing projects and render frames…",
            );
            d.update(cx, |disk, cx| {
                disk.tree = Some(Arc::clone(&tree));
                disk.tree_revision += 1;
                disk.phase = Phase::Recognizing(text);
                cx.notify();
            });
            let report = cx
                .background_spawn(async move {
                    recognizers::recognize::external(&tree, &volume, 30, &|_: &str| {})
                })
                .await;
            let url = d.read_with(cx, |disk, _| disk.report_path());
            {
                let report = report.clone();
                cx.background_spawn(async move { rs::save(&report, &url) })
                    .await;
            }
            d.update(cx, |disk, cx| {
                if let Some(v) = disk_core::volume::external_volumes()
                    .into_iter()
                    .find(|v| v.uuid == disk.id)
                {
                    disk.volume = v;
                }
                disk.report = Some(report);
                disk.phase = Phase::Idle;
                cx.notify();
            });
            this.update(cx, |m, cx| m.reset_selection(cx)).ok();
        });
        self.external_scan_tasks.insert(disk_id, task);
    }

    // ---- cleaning

    /// Stops the run on screen at its next step.
    pub fn stop_clean(&mut self, cx: &mut Context<Self>) {
        let stop = self.clean_cancel.clone();
        stop.store(true, Ordering::Relaxed);
        if let Some(run) = &mut self.clean_run {
            run.stopping = true;
        }
        // Unblock any background cleanup worker waiting on a force-quit confirmation prompt.
        self.force_quit = None;
        if let Some(tx) = self.force_quit_answer.take() {
            let _ = tx.send(false);
        }
        cx.notify();
    }

    /// Back to the window from a finished run.
    pub fn close_clean_run(&mut self, cx: &mut Context<Self>) {
        if self.clean_run.as_ref().is_some_and(CleanRun::finished) {
            self.clean_run = None;
            self.clean_run_settled = false;
            cx.notify();
        }
    }

    pub fn clean(&mut self, cx: &mut Context<Self>) {
        let custom_items = self.clean_custom_items.take();
        let is_custom = custom_items.is_some();
        let disk = if is_custom {
            None
        } else {
            self.clean_disk.clone()
        };
        let things = if is_custom {
            Vec::new()
        } else {
            self.disk_things(cx)
        };
        let items = match custom_items {
            Some(list) => list,
            None => match &disk {
                Some(d) => Planner::plan(&d.read(cx).things(), Some(&self.selection)).items,
                None => Planner::plan(&things, Some(&self.selection)).items,
            },
        };
        if items.is_empty() {
            self.confirming = false;
            self.clean_focus = None;
            cx.notify();
            return;
        }
        let disk_name = disk.as_ref().map(|d| d.read(cx).volume.name.clone());
        let run = CleanRun::new(&items, &things, disk_name);
        self.clean_run_settled = false;
        self.clean_run = Some(run);
        self.confirming = false;
        self.clean_focus = None;
        // Every run has its own stop switch; a cancelled one never leaks into the next.
        let stop = Arc::new(AtomicBool::new(false));
        self.clean_cancel = Arc::clone(&stop);
        cx.notify();
        let demo = self.demo.is_some();
        let task = cx.spawn(async move |this, cx| {
            if demo {
                Self::clean_demo(this.clone(), is_custom, cx).await;
                return;
            }
            let mount = disk
                .as_ref()
                .map(|d| d.read_with(cx, |d, _| d.volume.path.clone()))
                .unwrap_or_else(|| firmlinks::DATA_ROOT.to_string());
            let before = VolumeInfo::free_bytes(&mount);
            // Twice a second, so the number grows while a big folder goes.
            // Foreground, so it needs nothing from the background executor's thread pool.
            let meter = cx.spawn({
                let this = this.clone();
                let mount = mount.clone();
                async move |cx: &mut AsyncApp| {
                    let mut last_free = before;
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(500))
                            .await;
                        let m_bg = mount.clone();
                        let free = cx
                            .background_spawn(async move { VolumeInfo::free_bytes(&m_bg) })
                            .await;
                        if free == last_free {
                            continue;
                        }
                        last_free = free;
                        if this
                            .update(cx, |m, cx| {
                                if let Some(run) = &mut m.clean_run {
                                    run.measure(free, before);
                                }
                                cx.notify();
                            })
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            });
            let mut done_ids: HashSet<String> = HashSet::new();
            // With the helper on, an app that belongs to the system goes without Finder's password
            // dialog, and what it left running as root is stopped first.
            let elevate = crate::helper::is_on();
            for (n, item) in items.iter().enumerate() {
                let stopping = this
                    .read_with(cx, |m, _| {
                        m.clean_run.as_ref().is_some_and(CleanRun::stopping)
                    })
                    .unwrap_or(true);
                if stopping {
                    break;
                }
                let label = item.label.clone();
                this.update(cx, |m, cx| {
                    m.phase = Phase::Cleaning {
                        current: label.clone(),
                        done: n,
                        total: items.len(),
                    };
                    if let Some(run) = &mut m.clean_run
                        && let Some(row) = run.rows.get_mut(n)
                    {
                        row.state = RowState::Running;
                    }
                    cx.notify();
                })
                .ok();
                let outcome =
                    Self::run_one(this.clone(), cx, item.clone(), Arc::clone(&stop), elevate).await;
                this.update(cx, |m, cx| {
                    if let Some(run) = &mut m.clean_run
                        && let Some(row) = run.rows.get_mut(n)
                    {
                        row.note = None;
                        // Stopped before it began: it counts with the items that never ran.
                        match outcome.as_ref().map(|o| &o.status) {
                            None => {}
                            Some(Status::Done) => row.state = RowState::Done,
                            Some(Status::Skipped) => {
                                row.state = RowState::Skipped(
                                    outcome.clone().map(|o| o.message).unwrap_or_default(),
                                )
                            }
                            Some(Status::Failed) => {
                                row.state = RowState::Failed(
                                    outcome.clone().map(|o| o.message).unwrap_or_default(),
                                )
                            }
                            Some(Status::Stopped) => {
                                row.state = RowState::Skipped(
                                    outcome.clone().map(|o| o.message).unwrap_or_default(),
                                );
                                run.interrupted = true;
                            }
                        }
                    }
                    if matches!(outcome.as_ref().map(|o| &o.status), Some(Status::Done)) {
                        done_ids.insert(item.id.clone());
                        done_ids.extend(item.covers.iter().cloned());
                    }
                    cx.notify();
                })
                .ok();
            }
            drop(meter);
            let free = VolumeInfo::free_bytes(&mount);
            this.update(cx, |m, cx| {
                if let Some(run) = &mut m.clean_run {
                    run.measure(free, before);
                }
                cx.notify();
            })
            .ok();
            if let Some(d) = &disk {
                // External disks are not followed live: drop what is gone, then scan again for the map.
                let report = d.read_with(cx, |d, _| d.report.clone());
                if let Some(mut r) = report {
                    for t in r.things.iter_mut() {
                        t.items.retain(|i| !done_ids.contains(&i.id));
                    }
                    r.things.retain(|t| !t.items.is_empty());
                    let url = d.read_with(cx, |d, _| d.report_path());
                    {
                        let saved = r.clone();
                        cx.background_spawn(async move { rs::save(&saved, &url) })
                            .await;
                    }
                    d.update(cx, |disk, cx| {
                        disk.report = Some(r);
                        cx.notify();
                    });
                }
                let again = !done_ids.is_empty();
                if again {
                    let d = d.clone();
                    this.update(cx, |m, cx| m.scan_external(&d, false, cx)).ok();
                }
            } else if is_custom {
                // Drop cleaned items from System Scan & Agent Sessions reports right away.
                this.update(cx, |m, cx| {
                    if let Some(report) = &mut m.system_scan {
                        for cat in &mut report.categories {
                            for g in &mut cat.groups {
                                g.items.retain(|i| !done_ids.contains(&i.id));
                            }
                            cat.groups.retain(|g| !g.items.is_empty());
                        }
                    }
                    m.system_scan_selection.retain(|id| !done_ids.contains(id));
                    if let Some(report) = &mut m.agent_sessions {
                        report.prune_done(&done_ids);
                    }
                    m.agent_sessions_selection
                        .retain(|id| !done_ids.contains(id));
                    m.volume = VolumeInfo::of(firmlinks::DATA_ROOT);
                    cx.notify();
                })
                .ok();
            } else {
                // Drop what is gone at once; the index itself follows from FSEvents.
                let saved = this
                    .update(cx, |m, cx| {
                        m.cleaned = Some((now(), done_ids.clone()));
                        let saved = if let Some(mut r) = m.base_report.take() {
                            for t in r.things.iter_mut() {
                                t.items.retain(|i| !done_ids.contains(&i.id));
                            }
                            r.things.retain(|t| {
                                !t.items.is_empty()
                                    || t.kind == ThingKind::System
                                    || t.kind == ThingKind::AppData
                            });
                            m.base_report = Some(r.clone());
                            m.refresh_derived(cx);
                            Some(r)
                        } else {
                            None
                        };
                        m.volume = VolumeInfo::of(firmlinks::DATA_ROOT);
                        cx.notify();
                        saved
                    })
                    .ok()
                    .flatten();
                if let Some(saved) = saved {
                    cx.background_spawn(async move { rs::save(&saved, &rs::report_path()) })
                        .await;
                }
            }
            this.update(cx, |m, cx| {
                m.selection.retain(|id| !done_ids.contains(id));
                m.user_on.retain(|id| !done_ids.contains(id));
                m.user_off.retain(|id| !done_ids.contains(id));
                m.clean_disk = None;
                m.rebuild_summary();
                if let Some(run) = &mut m.clean_run {
                    run.finish();
                }
                m.phase = Phase::Idle;
                cx.notify();
            })
            .ok();
            // After the end of the run has been shown in place, with its animations.
            cx.background_executor().timer(Duration::from_secs(1)).await;
            this.update(cx, |m, cx| {
                m.clean_run_settled = true;
                cx.notify();
            })
            .ok();
            if disk.is_none() {
                this.update(cx, |m, _| m.wake()).ok();
            }
        });
        self.clean_task = Some(task);
    }

    /// One item on a background thread. The executor's notes and its one question ("force quit
    /// this program?") come back to the window, which answers through the model.
    async fn run_one(
        this: WeakEntity<Self>,
        cx: &mut AsyncApp,
        item: ReclaimItem,
        stop: Arc<AtomicBool>,
        elevate: bool,
    ) -> Option<Outcome> {
        type Ask = (ForceQuitPrompt, std::sync::mpsc::Sender<bool>);
        let (note_tx, note_rx) = std::sync::mpsc::channel::<String>();
        let (ask_tx, ask_rx) = std::sync::mpsc::channel::<Ask>();
        let notes = Arc::new(Mutex::new(note_rx));
        let asks = Arc::new(Mutex::new(ask_rx));
        let work = {
            let stop = Arc::clone(&stop);
            let note_tx = note_tx.clone();
            let ask_tx = ask_tx.clone();
            cx.background_spawn(async move {
                let store = Store::open_default().ok();
                let mut executor = Executor::new(store.as_ref(), |_: &str| {})
                    .is_cancelled(move || stop.load(Ordering::Relaxed));
                executor = executor.note(move |text: &str| {
                    let _ = note_tx.send(text.to_string());
                });
                // Asked from this thread: it waits for the window's answer.
                executor = executor.confirm_force_quit(
                    move |blocked: &ReclaimItem, executable: &str, pid: i32| {
                        let (answer_tx, answer_rx) = std::sync::mpsc::channel::<bool>();
                        let prompt = ForceQuitPrompt {
                            item_label: blocked.label.clone(),
                            executable: executable.to_string(),
                            pid,
                        };
                        if ask_tx.send((prompt, answer_tx)).is_err() {
                            return false;
                        }
                        answer_rx.recv().unwrap_or(false)
                    },
                );
                if elevate {
                    executor = executor
                        .elevate(|path: &str| privileged::helper_client::trash_app(path, 120.0));
                }
                executor.run(std::slice::from_ref(&item)).first().cloned()
            })
        };
        let mut work = Box::pin(work);
        loop {
            let tick = Box::pin(cx.background_executor().timer(Duration::from_millis(100)));
            match futures::future::select(work.as_mut(), tick).await {
                futures::future::Either::Left((outcome, _)) => return outcome,
                futures::future::Either::Right(((), _)) => loop {
                    // One question at a time: the next is taken once this one is answered.
                    let asked = asks.lock().expect("prompt lock").try_recv().ok();
                    if let Some((prompt, answer_tx)) = asked {
                        let shown = this
                            .update(cx, |m, cx| {
                                if m.clean_run.as_ref().is_some_and(CleanRun::stopping) {
                                    return false;
                                }
                                m.force_quit = Some(prompt);
                                m.force_quit_answer = Some(answer_tx);
                                cx.notify();
                                true
                            })
                            .unwrap_or(false);
                        if !shown {
                            return None;
                        }
                        continue;
                    }
                    // Notes from the executor ("Finder is asking for a password") reach the running row.
                    let mut arrived = false;
                    while let Ok(text) = notes.lock().expect("note lock").try_recv() {
                        arrived = true;
                        this.update(cx, |m, cx| {
                            if let Some(run) = &mut m.clean_run
                                && let Some(n) =
                                    run.rows.iter().position(|r| r.state == RowState::Running)
                            {
                                run.note(text.clone(), n);
                                cx.notify();
                            }
                        })
                        .ok();
                    }
                    if !arrived {
                        break;
                    }
                },
            }
        }
    }

    /// Clean Up in demo mode: the items leave the lists and free space grows; nothing runs.
    async fn clean_demo(this: WeakEntity<Self>, is_custom: bool, cx: &mut AsyncApp) {
        let count = this
            .read_with(cx, |m, _| m.clean_run.as_ref().map(|r| r.rows.len()))
            .ok()
            .flatten()
            .unwrap_or(0);
        let mut ids: HashSet<String> = HashSet::new();
        for n in 0..count {
            let next = this
                .update(cx, |m, cx| {
                    let run = m.clean_run.as_mut()?;
                    if run.stopping() {
                        return None;
                    }
                    let row = run.rows.get_mut(n)?;
                    row.state = RowState::Running;
                    let item = row.item.clone();
                    m.phase = Phase::Cleaning {
                        current: item.label.clone(),
                        done: n,
                        total: count,
                    };
                    cx.notify();
                    Some(item)
                })
                .ok()
                .flatten();
            let Some(item) = next else { break };
            // Slow enough to watch; bigger items take a little longer.
            let wait = 500 + (item.estimate / 20_000_000).min(900);
            cx.background_executor()
                .timer(Duration::from_millis(wait))
                .await;
            let trash = item.action.is_trash_only();
            let estimate = item.estimate;
            ids.insert(item.id.clone());
            ids.extend(item.covers.iter().cloned());
            this.update(cx, |m, cx| {
                if let Some(run) = &mut m.clean_run {
                    if let Some(row) = run.rows.get_mut(n) {
                        row.state = RowState::Done;
                    }
                    // What goes to the Trash still takes space, as in a real run.
                    if !trash {
                        run.add(estimate);
                    }
                }
                cx.notify();
            })
            .ok();
        }
        this.update(cx, |m, cx| {
            let freed = m.clean_run.as_ref().map(CleanRun::freed).unwrap_or(0);
            if is_custom {
                if let Some(report) = &mut m.system_scan {
                    for cat in &mut report.categories {
                        for g in &mut cat.groups {
                            g.items.retain(|i| !ids.contains(&i.id));
                        }
                        cat.groups.retain(|g| !g.items.is_empty());
                    }
                }
                m.system_scan_selection.retain(|id| !ids.contains(id));
                if let Some(report) = &mut m.agent_sessions {
                    report.prune_done(&ids);
                }
                m.agent_sessions_selection.retain(|id| !ids.contains(id));
                m.volume.free += freed;
            } else if let Some(d) = &m.clean_disk {
                d.update(cx, |disk, cx| {
                    disk.drop_items(&ids, false);
                    disk.volume.free += freed;
                    cx.notify();
                });
            } else if let Some(mut r) = m.report.take() {
                for t in r.things.iter_mut() {
                    t.items.retain(|i| !ids.contains(&i.id));
                }
                r.things.retain(|t| {
                    !t.items.is_empty()
                        || t.kind == ThingKind::System
                        || t.kind == ThingKind::AppData
                });
                m.set_report(r, cx);
                m.volume.free += freed;
            }
            m.selection.retain(|id| !ids.contains(id));
            m.rebuild_summary();
            if let Some(run) = &mut m.clean_run {
                run.finish();
            }
            m.phase = Phase::Idle;
            cx.notify();
        })
        .ok();
        // After the end of the run has been shown in place, with its animations.
        cx.background_executor().timer(Duration::from_secs(1)).await;
        this.update(cx, |m, cx| {
            m.clean_run_settled = true;
            cx.notify();
        })
        .ok();
    }
}

fn demo_startup_groups() -> Vec<StartupGroup> {
    let home = paths::home_dir();
    vec![
        StartupGroup {
            id: "unknown".into(),
            title: fmtx::l("未知应用", "Unknown App"),
            app_path: None,
            items: vec![
                StartupItem {
                    id: "demo-st-1".into(),
                    label: "homebrew.mxcl.postgresql@18".into(),
                    file_name: "homebrew.mxcl.postgresql@18.plist".into(),
                    path: format!("{home}/Library/LaunchAgents/homebrew.mxcl.postgresql@18.plist"),
                    kind: StartupKind::UserAgent,
                    enabled: true,
                    broken: false,
                    executable: Some("/opt/homebrew/opt/postgresql@18/bin/postgres".into()),
                    app_name: None,
                    app_path: None,
                },
                StartupItem {
                    id: "demo-st-2".into(),
                    label: "com.github.facebook.watchman".into(),
                    file_name: "com.github.facebook.watchman.plist".into(),
                    path: format!("{home}/Library/LaunchAgents/com.github.facebook.watchman.plist"),
                    kind: StartupKind::UserAgent,
                    enabled: true,
                    broken: false,
                    executable: Some("/opt/homebrew/bin/watchman".into()),
                    app_name: None,
                    app_path: None,
                },
                StartupItem {
                    id: "demo-st-3".into(),
                    label: "us.zoom.ZoomDaemon".into(),
                    file_name: "us.zoom.ZoomDaemon.plist".into(),
                    path: "/Library/LaunchDaemons/us.zoom.ZoomDaemon.plist".into(),
                    kind: StartupKind::SystemDaemon,
                    enabled: true,
                    broken: false,
                    executable: Some("/Library/PrivilegedHelperTools/us.zoom.ZoomDaemon".into()),
                    app_name: None,
                    app_path: None,
                },
                StartupItem {
                    id: "demo-st-4".into(),
                    label: "com.oldtool.updater".into(),
                    file_name: "com.oldtool.updater.plist".into(),
                    path: format!("{home}/Library/LaunchAgents/com.oldtool.updater.plist"),
                    kind: StartupKind::UserAgent,
                    enabled: false,
                    broken: true,
                    executable: Some("/Applications/OldTool.app/Contents/MacOS/updater".into()),
                    app_name: None,
                    app_path: None,
                },
            ],
        },
        StartupGroup {
            id: "/Applications/Alfred 5.app".into(),
            title: "Alfred 5".into(),
            app_path: Some("/Applications/Alfred 5.app".into()),
            items: vec![StartupItem {
                id: "demo-st-5".into(),
                label: "Alfred 5".into(),
                file_name: "Alfred 5.app".into(),
                path: "/Applications/Alfred 5.app".into(),
                kind: StartupKind::LoginItem,
                enabled: true,
                broken: false,
                executable: Some("/Applications/Alfred 5.app".into()),
                app_name: Some("Alfred 5".into()),
                app_path: Some("/Applications/Alfred 5.app".into()),
            }],
        },
        StartupGroup {
            id: "/Applications/Docker.app".into(),
            title: "Docker Desktop".into(),
            app_path: Some("/Applications/Docker.app".into()),
            items: vec![
                StartupItem {
                    id: "demo-st-6".into(),
                    label: "Docker".into(),
                    file_name: "Docker.app".into(),
                    path: "/Applications/Docker.app".into(),
                    kind: StartupKind::LoginItem,
                    enabled: false,
                    broken: false,
                    executable: Some("/Applications/Docker.app".into()),
                    app_name: Some("Docker Desktop".into()),
                    app_path: Some("/Applications/Docker.app".into()),
                },
                StartupItem {
                    id: "demo-st-7".into(),
                    label: "com.docker.vmnetd".into(),
                    file_name: "com.docker.vmnetd.plist".into(),
                    path: "/Library/LaunchDaemons/com.docker.vmnetd.plist".into(),
                    kind: StartupKind::SystemDaemon,
                    enabled: true,
                    broken: false,
                    executable: Some("/Library/PrivilegedHelperTools/com.docker.vmnetd".into()),
                    app_name: Some("Docker Desktop".into()),
                    app_path: Some("/Applications/Docker.app".into()),
                },
            ],
        },
    ]
}

fn demo_system_scan() -> SystemScanReport {
    let home = paths::home_dir();
    let del = |id: &str, label: &str, path: String, bytes: u64, reason: String, pre: bool| {
        ReclaimItem::new(
            id.to_string(),
            label.to_string(),
            Some(path.clone()),
            bytes,
            None,
            Tier::Regenerable,
            ReclaimAction::Delete { path },
            Some(fmtx::l(
                "下次运行时自动重建",
                "rebuilt automatically when needed",
            )),
            reason,
            pre,
        )
    };
    let trash = |id: &str, label: &str, path: String, bytes: u64, reason: String, pre: bool| {
        ReclaimItem::new(
            id.to_string(),
            label.to_string(),
            Some(path.clone()),
            bytes,
            None,
            Tier::Yours,
            ReclaimAction::Trash { path },
            Some(fmtx::l("可从废纸篓放回原处", "recoverable from the Trash")),
            reason,
            pre,
        )
    };
    SystemScanReport {
        created_at: now(),
        categories: vec![
            SystemCategory {
                kind: SystemCategoryKind::SystemJunk,
                groups: vec![
                    SystemJunkGroup {
                        id: "demo-sys-caches".into(),
                        title: fmtx::l("系统缓存", "System Caches"),
                        description: fmtx::l(
                            "系统应用产生的缓存与窗口状态",
                            "Caches and window states created by system apps",
                        ),
                        app_path: None,
                        items: vec![
                            del(
                                "d-sc-1",
                                "com.apple.helpd",
                                format!("{home}/Library/Caches/com.apple.helpd"),
                                480_000_000,
                                fmtx::l("系统帮助缓存", "System Help cache"),
                                true,
                            ),
                            del(
                                "d-sc-2",
                                "com.apple.bird",
                                format!("{home}/Library/Caches/com.apple.bird"),
                                340_000_000,
                                fmtx::l("系统同步临时缓存", "System temporary cache"),
                                true,
                            ),
                        ],
                    },
                    SystemJunkGroup {
                        id: "demo-sys-logs".into(),
                        title: fmtx::l("系统日志", "System Logs"),
                        description: fmtx::l(
                            "系统运行时产生的日志或诊断报告，用于系统监控或排错",
                            "Runtime logs and diagnostic crash reports",
                        ),
                        app_path: None,
                        items: vec![
                            del(
                                "d-sl-1",
                                "DiagnosticReports/WindowServer.ips",
                                format!("{home}/Library/Logs/DiagnosticReports/WindowServer.ips"),
                                215_000_000,
                                fmtx::l("系统崩溃与诊断日志", "System diagnostic report"),
                                true,
                            ),
                            del(
                                "d-sl-2",
                                "CoreSimulator/sim.log",
                                format!("{home}/Library/Logs/CoreSimulator/sim.log"),
                                148_000_000,
                                fmtx::l("系统运行日志", "System runtime log"),
                                true,
                            ),
                        ],
                    },
                    SystemJunkGroup {
                        id: "demo-sys-broken".into(),
                        title: fmtx::l("损坏的启动项", "Broken Startup Items"),
                        description: fmtx::l(
                            "应用程序或服务被移除后，对应启动配置的残留文件",
                            "Orphaned LaunchAgent plists whose target executable is missing",
                        ),
                        app_path: None,
                        items: vec![trash(
                            "d-sb-1",
                            "com.oldtool.updater.plist",
                            format!("{home}/Library/LaunchAgents/com.oldtool.updater.plist"),
                            4096,
                            fmtx::l("指向的程序已不存在", "Target program no longer exists"),
                            true,
                        )],
                    },
                    SystemJunkGroup {
                        id: "demo-sys-trash".into(),
                        title: fmtx::l("废纸篓", "Trash"),
                        description: fmtx::l(
                            "清理前请确认废纸篓中的文件都是可删除的",
                            "Items currently in your Trash",
                        ),
                        app_path: None,
                        items: vec![del(
                            "d-st-1",
                            "old-export.mov",
                            format!("{home}/.Trash/old-export.mov"),
                            740_000_000,
                            fmtx::l("废纸篓中的项目", "Item in Trash"),
                            false,
                        )],
                    },
                ],
            },
            SystemCategory {
                kind: SystemCategoryKind::AppJunk,
                groups: vec![
                    SystemJunkGroup {
                        id: "demo-aj-xcode".into(),
                        title: fmtx::l("Xcode 开发垃圾", "Xcode Dev Junk"),
                        description: fmtx::l(
                            "默认清理 Xcode 缓存、构建中间产物及模拟器日志",
                            "Xcode DerivedData, app caches, and Simulator logs",
                        ),
                        app_path: Some("/Applications/Xcode.app".into()),
                        items: vec![
                            del(
                                "d-ax-1",
                                "DerivedData/Broom-abc",
                                format!("{home}/Library/Developer/Xcode/DerivedData/Broom-abc"),
                                1_820_000_000,
                                fmtx::l("Xcode 构建中间产物", "Xcode DerivedData"),
                                true,
                            ),
                            del(
                                "d-ax-2",
                                "com.apple.dt.Xcode",
                                format!("{home}/Library/Caches/com.apple.dt.Xcode"),
                                310_000_000,
                                fmtx::l("Xcode 应用缓存", "Xcode cache"),
                                true,
                            ),
                        ],
                    },
                    SystemJunkGroup {
                        id: "demo-aj-wechat".into(),
                        title: fmtx::l("微信", "WeChat"),
                        description: fmtx::l(
                            "清理微信缓存文件及运行日志，展开查看具体可清理项",
                            "Caches and runtime logs for WeChat",
                        ),
                        app_path: Some("/Applications/WeChat.app".into()),
                        items: vec![
                            del(
                                "d-aw-1",
                                "运行日志 · log",
                                format!(
                                    "{home}/Library/Containers/com.tencent.xinWeChat/Data/Library/Logs/log"
                                ),
                                245_000_000,
                                fmtx::l("应用运行日志文件", "App runtime logs"),
                                true,
                            ),
                            del(
                                "d-aw-2",
                                "容器缓存 · Caches",
                                format!(
                                    "{home}/Library/Containers/com.tencent.xinWeChat/Data/Library/Caches/com.tencent.xinWeChat"
                                ),
                                412_000_000,
                                fmtx::l("应用缓存文件", "App cache"),
                                true,
                            ),
                        ],
                    },
                    SystemJunkGroup {
                        id: "demo-aj-other".into(),
                        title: fmtx::l("其它应用", "Other Apps"),
                        description: fmtx::l(
                            "其余应用的缓存及运行日志文件",
                            "Caches and runtime logs from remaining apps",
                        ),
                        app_path: None,
                        items: vec![
                            del(
                                "d-ao-1",
                                "运行日志 · Warp",
                                format!("{home}/Library/Logs/warp.log"),
                                42_000_000,
                                fmtx::l("应用运行日志文件", "App runtime logs"),
                                true,
                            ),
                            del(
                                "d-ao-2",
                                "Code/Crashpad",
                                format!("{home}/Library/Application Support/Code/Crashpad"),
                                68_000_000,
                                fmtx::l("应用运行与崩溃日志", "App crash logs"),
                                true,
                            ),
                        ],
                    },
                    SystemJunkGroup {
                        id: "demo-aj-pkg".into(),
                        title: fmtx::l("安装包", "Installers"),
                        description: fmtx::l(
                            "清理不用的安装包（移到废纸篓）",
                            "Unused .dmg / .pkg installers in Downloads",
                        ),
                        app_path: None,
                        items: vec![trash(
                            "d-ap-1",
                            "Docker.dmg",
                            format!("{home}/Downloads/Docker.dmg"),
                            620_000_000,
                            fmtx::l("下载目录中的安装包", "Installer in Downloads"),
                            false,
                        )],
                    },
                ],
            },
            SystemCategory {
                kind: SystemCategoryKind::InternetJunk,
                groups: vec![
                    SystemJunkGroup {
                        id: "demo-in-mail".into(),
                        title: fmtx::l("Mail 缓存", "Mail Cache"),
                        description: fmtx::l(
                            "收发邮件会下载大量的附件，可以将不会用到的缓存移除",
                            "Cached mail attachments and temporary previews",
                        ),
                        app_path: Some("/System/Applications/Mail.app".into()),
                        items: vec![del(
                            "d-im-1",
                            "com.apple.mail",
                            format!("{home}/Library/Caches/com.apple.mail"),
                            520_000_000,
                            fmtx::l("邮件附件缓存", "Mail cache"),
                            true,
                        )],
                    },
                    SystemJunkGroup {
                        id: "demo-in-safari".into(),
                        title: "Safari".into(),
                        description: fmtx::l(
                            "Safari 加载页面时缓存的一些网页或资源",
                            "Cached web pages and resources for Safari",
                        ),
                        app_path: Some("/Applications/Safari.app".into()),
                        items: vec![del(
                            "d-is-1",
                            "com.apple.Safari",
                            format!("{home}/Library/Caches/com.apple.Safari"),
                            940_000_000,
                            fmtx::l("Safari 网页缓存", "Safari web cache"),
                            true,
                        )],
                    },
                    SystemJunkGroup {
                        id: "demo-in-chrome".into(),
                        title: "Chrome".into(),
                        description: fmtx::l(
                            "Chrome 加载页面时缓存的一些网页或资源",
                            "Cached web pages and resources for Chrome",
                        ),
                        app_path: Some("/Applications/Google Chrome.app".into()),
                        items: vec![del(
                            "d-ic-1",
                            "Google/Chrome",
                            format!("{home}/Library/Caches/Google/Chrome"),
                            1_750_000_000,
                            fmtx::l("Chrome 网页缓存", "Chrome web cache"),
                            true,
                        )],
                    },
                ],
            },
        ],
    }
}

fn demo_agent_sessions() -> AgentSessionsReport {
    let now_ts = now();
    let home = paths::home_dir();
    let day = 86_400.0;

    let mk_session = |id: &str,
                      agent: AgentKind,
                      title: String,
                      subtitle: Option<String>,
                      path: String,
                      project_path: Option<String>,
                      project_exists: Option<bool>,
                      bytes: u64,
                      companion_bytes: u64,
                      age_secs: f64,
                      is_active: bool| {
        let item = ReclaimItem::new(
            id,
            title.clone(),
            Some(path.clone()),
            bytes,
            Some(bytes),
            Tier::Yours,
            ReclaimAction::Trash { path: path.clone() },
            None,
            fmtx::l(
                "演示会话记录（移入废纸篓可还原）",
                "Demo session (recoverable from Trash)",
            ),
            false,
        );
        let slim_item = (companion_bytes > 0).then(|| {
            ReclaimItem::new(
                format!("{id}:slim"),
                fmtx::l(
                    &format!("{title}（仅清截图/临时文件）"),
                    &format!("{title} (uploads & scratch only)"),
                ),
                Some(path),
                companion_bytes,
                Some(companion_bytes),
                Tier::Regenerable,
                ReclaimAction::Trash {
                    path: format!("{home}/.gemini/antigravity-cli/brain/demo/.user_uploaded"),
                },
                None,
                fmtx::l(
                    "仅清理上传附件与临时草稿，保留完整对话记录",
                    "Clears uploads and scratch while keeping the transcript",
                ),
                false,
            )
        });
        AgentSessionEntry {
            id: id.into(),
            agent,
            entry_kind: SessionEntryKind::Session,
            title,
            subtitle,
            project_path,
            project_exists,
            bytes,
            companion_bytes,
            modified: now_ts - age_secs,
            is_active,
            item,
            slim_item,
        }
    };

    let mk_companion =
        |id: &str, agent: AgentKind, title: String, path: String, bytes: u64, age_secs: f64| {
            let item = ReclaimItem::new(
                id,
                title.clone(),
                Some(path.clone()),
                bytes,
                Some(bytes),
                Tier::Regenerable,
                ReclaimAction::Trash { path },
                None,
                fmtx::l(
                    "附属日志与快照，清理不影响对话记录和配置",
                    "Auxiliary logs & snapshots; safe without losing settings",
                ),
                false,
            );
            AgentSessionEntry {
                id: id.into(),
                agent,
                entry_kind: SessionEntryKind::Companion,
                title,
                subtitle: Some(fmtx::l("附属瘦身项", "Companion bloat")),
                project_path: None,
                project_exists: None,
                bytes,
                companion_bytes: bytes,
                modified: now_ts - age_secs,
                is_active: false,
                item,
                slim_item: None,
            }
        };

    AgentSessionsReport {
        created_at: now_ts,
        entries: vec![
            mk_session(
                "demo-ag-1",
                AgentKind::Antigravity,
                fmtx::l(
                    "Liquid Glass 桌面界面与毛玻璃重构",
                    "Liquid Glass desktop UI redesign",
                ),
                Some("Antigravity CLI".into()),
                format!("{home}/.gemini/antigravity-cli/brain/demo-live-01"),
                Some(format!("{home}/Repositories/broom")),
                Some(true),
                68_400_000,
                42_100_000,
                180.0,
                true,
            ),
            mk_session(
                "demo-ag-2",
                AgentKind::Antigravity,
                fmtx::l(
                    "分析 14 张界面截图并导出设计规范",
                    "Analyze 14 UI screenshots & export tokens",
                ),
                Some("Antigravity CLI".into()),
                format!("{home}/.gemini/antigravity-cli/brain/demo-big-02"),
                Some(format!("{home}/Repositories/broom")),
                Some(true),
                124_000_000,
                96_500_000,
                14.0 * day,
                false,
            ),
            mk_session(
                "demo-cc-1",
                AgentKind::ClaudeCode,
                fmtx::l(
                    "排查临时沙盒多仓库构建失败",
                    "Debug temporary sandbox multi-repo build",
                ),
                None,
                format!("{home}/.claude/projects/-private-tmp-harness-demo/sess-1.jsonl"),
                Some("/private/tmp/harness-demo-workspace".into()),
                Some(false),
                48_200_000,
                0,
                42.0 * day,
                false,
            ),
            mk_session(
                "demo-cc-2",
                AgentKind::ClaudeCode,
                fmtx::l(
                    "重构 fastscan 并发目录遍历器",
                    "Refactor fastscan parallel directory walker",
                ),
                None,
                format!("{home}/.claude/projects/-Users-demo-broom/sess-2.jsonl"),
                Some(format!("{home}/Repositories/broom")),
                Some(true),
                19_800_000,
                0,
                9.0 * day,
                false,
            ),
            mk_companion(
                "demo-cc-fh",
                AgentKind::ClaudeCode,
                fmtx::l(
                    "Claude Code 文件编辑快照 (file-history)",
                    "Claude Code file edit snapshots (file-history)",
                ),
                format!("{home}/.claude/file-history"),
                312_000_000,
                5.0 * day,
            ),
            mk_session(
                "demo-cx-1",
                AgentKind::Codex,
                fmtx::l(
                    "迁移旧实验仓库的 Rust 2024 lint 规则",
                    "Migrate archived experiment to Rust 2024",
                ),
                Some(fmtx::l("已归档会话", "Archived session")),
                format!("{home}/.codex/archived_sessions/rollout-2026-09-12.jsonl"),
                Some(format!("{home}/Repositories/old-experiment")),
                Some(false),
                31_500_000,
                0,
                68.0 * day,
                false,
            ),
            mk_companion(
                "demo-cx-tmp",
                AgentKind::Codex,
                fmtx::l(
                    "Codex 残留临时状态文件 (18 个)",
                    "Codex stale temp state files (18)",
                ),
                format!("{home}/.codex"),
                46_000_000,
                21.0 * day,
            ),
            mk_companion(
                "demo-oc-snap",
                AgentKind::OpenCode,
                fmtx::l("OpenCode 文件快照 (snapshot)", "OpenCode file snapshots"),
                format!("{home}/.local/share/opencode/snapshot"),
                218_000_000,
                16.0 * day,
            ),
            mk_session(
                "demo-omp-1",
                AgentKind::Omp,
                fmtx::l(
                    "排查多端构建插件冲突并精简日志",
                    "Debug multi-target build plugin conflict",
                ),
                None,
                format!("{home}/.omp/agent/sessions/-Repositories-broom/2026-11-18_demo.jsonl"),
                Some(format!("{home}/Repositories/broom")),
                Some(true),
                54_200_000,
                38_600_000,
                18.0 * day,
                false,
            ),
            mk_companion(
                "demo-omp-blobs",
                AgentKind::Omp,
                fmtx::l(
                    "OMP 会话二进制附件缓存 (agent/blobs)",
                    "OMP session blobs cache (agent/blobs)",
                ),
                format!("{home}/.omp/agent/blobs"),
                142_000_000,
                12.0 * day,
            ),
            mk_session(
                "demo-cur-1",
                AgentKind::Cursor,
                "Cursor · legacy-dashboard".into(),
                Some(fmtx::l("工作区会话与状态库", "Workspace sessions & state")),
                format!("{home}/Library/Application Support/Cursor/User/workspaceStorage/deadbeef"),
                Some(format!("{home}/Repositories/legacy-dashboard")),
                Some(false),
                89_000_000,
                0,
                55.0 * day,
                false,
            ),
        ],
    }
}
