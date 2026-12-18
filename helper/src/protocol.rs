//! What the app sends the helper, and what the helper reports back.
//!
//! Both are plain JSON. The request is a file the helper reads; events are
//! JSON lines the helper appends to a file it creates itself. A future
//! SMAppService daemon carries exactly the same messages over XPC.

use fusabit_core::check::CheckItem;
use fusabit_core::ops::Operation;
use fusabit_core::ResizeLimits;
use serde::{Deserialize, Serialize};

/// Bumped when the request or the events change incompatibly.
pub const PROTOCOL_VERSION: u32 = 1;

/// Largest request file the helper reads.
pub const MAX_REQUEST_BYTES: u64 = 1024 * 1024;

/// Most operations in one request.
pub const MAX_OPERATIONS: usize = 64;

/// The helper's command line (after the program), the same for every way
/// of starting it: `--request <file> --events <file>`.
pub fn arguments(request: &std::path::Path, events: &std::path::Path) -> Vec<std::ffi::OsString> {
    vec![
        "--request".into(),
        request.as_os_str().to_owned(),
        "--events".into(),
        events.as_os_str().to_owned(),
    ]
}

/// What the helper is asked to do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Task {
    /// Run the queued operations (the default).
    #[default]
    Apply,
    /// Read-only: the file system, space in use and resize limits of the
    /// partitions of the one disk in `disks` (macOS lets only root read a
    /// physical disk). Answered with [`Event::Details`].
    Inspect,
    /// Read-only: check the one disk in `disks`, or one of its partitions,
    /// for errors. Answered with [`Event::Checked`].
    Check { partition: Option<String> },
    /// Finish the move a disconnection interrupted on the one disk in
    /// `disks` (`crate::moves`), from its progress record.
    ResumeMove,
    /// Forget the interrupted move on the one disk in `disks`: its record
    /// is deleted and the move can't be finished any more.
    DiscardMove,
    /// Mount (`mount`) or unmount one partition of the one disk in
    /// `disks` now (no data changes; Windows needs administrator rights
    /// for drive letters). Never forced: in use → [`Event::InUse`].
    Mount { partition: String, mount: bool },
    /// Read-only: which file system each partition of the disks in
    /// `disks` holds, read from the partitions themselves (Windows lets
    /// only an administrator read a disk; "Identify partition types").
    /// Answered with one [`Event::Details`] per disk (`disk` set). Never
    /// writes.
    Identify,
    /// Eject the one disk in `disks` now: every volume released, then
    /// detached (a disk image) or ejected (Windows needs administrator
    /// rights). Never forced: in use → [`Event::InUse`].
    Eject,
}

impl Task {
    /// A task that changes one disk without operations (mount, eject,
    /// an interrupted move): checked by `validate_one_disk_change`.
    pub fn changes_one_disk(&self) -> bool {
        matches!(
            self,
            Task::ResumeMove | Task::DiscardMove | Task::Mount { .. } | Task::Eject
        )
    }
}

/// One request: Apply (the queue, in order, and the whole disks it
/// touches), or a read-only [`Task`] on one disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    #[serde(default)]
    pub task: Task,
    /// Whole-disk identifiers (`disk4`). Must be exactly the disks the
    /// operations name; the helper refuses any other device.
    pub disks: Vec<String>,
    pub operations: Vec<Operation>,
    /// `FUSABIT_IMAGES_ONLY=1` in the app. Can only make the helper
    /// stricter (it also honours its own environment).
    #[serde(default)]
    pub images_only: bool,
}

/// What the helper read about one partition ([`Task::Inspect`]). The app
/// uses it only while the partition still starts at `offset` with `size`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PartitionDetails {
    pub partition: String,
    pub offset: Option<u64>,
    pub size: u64,
    /// [`fusabit_core::FsKind::key`].
    pub fs: String,
    pub volume_name: Option<String>,
    pub free_space: Option<u64>,
    pub resize_limits: Option<ResizeLimits>,
    /// [`fusabit_core::Partition::has_files`].
    #[serde(default)]
    pub has_files: Option<bool>,
}

/// A mounted partition apps are using ([`Event::InUse`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InUse {
    pub partition: String,
    /// The partition's name as shown in the app.
    pub name: String,
    /// The apps, by name ("Microsoft Word"); empty when unknown.
    pub apps: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StepState {
    Running,
    Done,
    Failed,
}

/// One line of the events file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    /// The request passed every check; steps are about to run.
    Started {
        steps: usize,
    },
    Step {
        step: usize,
        state: StepState,
    },
    /// A command is about to run (as shown to the user).
    Command {
        command: String,
    },
    /// A command of `step` finished and changed the disk as described
    /// (plain words). The report lists these also when a later command
    /// fails, so it never says "nothing was changed" when something was.
    Changed {
        step: usize,
        change: String,
    },
    /// A long command of `step` (moving a partition's data) is under way:
    /// `done` of `total` bytes copied and verified.
    Progress {
        step: usize,
        done: u64,
        total: u64,
    },
    /// Partitions apps have files open on: nothing was unmounted or
    /// written (checked before the first step), or the step that needed
    /// them unmounted stopped before writing.
    InUse {
        items: Vec<InUse>,
    },
    /// The disk of `step` disappeared (disconnected) while it ran: the run
    /// stopped there. `resumable`: the step was a move whose progress is
    /// recorded, so it can be finished when the disk is back.
    Disconnected {
        step: usize,
        disk: String,
        resumable: bool,
    },
    /// "Stop after this step": the run stopped after `completed` steps;
    /// the others did not run.
    Stopped {
        completed: usize,
    },
    /// Something the user should know after the run (e.g. a partition
    /// left unmounted because its step failed).
    Note {
        message: String,
    },
    /// [`Task::Inspect`]: what was read. Apply sends it too, at the end,
    /// for every disk it changed (`disk` set): what it read there (as
    /// root on a physical disk), so the app shows the real file systems
    /// even where macOS can't read them.
    Details {
        partitions: Vec<PartitionDetails>,
        /// The disk (Apply); `None` for Inspect (its one disk).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        disk: Option<String>,
        /// The disk holds an MBR without partitions, which macOS reports
        /// as no partition table at all.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        empty_mbr: bool,
    },
    /// [`Task::Check`]: one line per thing checked.
    Checked {
        items: Vec<CheckItem>,
        /// A repair of the whole disk's partition map can be queued.
        disk_repairable: bool,
    },
    /// The request was refused; nothing ran.
    Refused {
        message: String,
    },
    /// The run ended: `completed` steps finished; `error` says why it
    /// stopped early.
    Finished {
        completed: usize,
        error: Option<String>,
        needs_admin: bool,
    },
}
