//! What the app sends the helper, and what the helper reports back.
//!
//! Both are plain JSON. The request is a file the helper reads; events are
//! JSON lines the helper appends to a file it creates itself. A future
//! SMAppService daemon carries exactly the same messages over XPC.

use fusabit_core::ops::Operation;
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

/// One Apply: the queue, in order, and the whole disks it touches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub version: u32,
    /// Whole-disk identifiers (`disk4`). Must be exactly the disks the
    /// operations name; the helper refuses any other device.
    pub disks: Vec<String>,
    pub operations: Vec<Operation>,
    /// `FUSABIT_IMAGES_ONLY=1` in the app. Can only make the helper
    /// stricter (it also honours its own environment).
    #[serde(default)]
    pub images_only: bool,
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
