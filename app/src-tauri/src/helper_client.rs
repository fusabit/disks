//! Starts `fusabit-helper` for one Apply (or one read-only task: reading a
//! physical disk's partitions, checking it for errors) and reads its
//! progress.
//!
//! The app never writes to a disk itself. It writes a
//! [`Request`] (JSON) to a private temporary folder and starts the helper
//! with the request file and an events file the helper creates; while the
//! helper runs, its events are read back as they appear.
//!
//! How it is started ([`Launch`]):
//! - [`Launch::Direct`]: as the user, for plans that only touch disk
//!   images (the user owns attached images; no prompt).
//! - [`Launch::Authorized`]: as root, through the standard macOS
//!   authorization prompt (password or Touch ID) when the plan touches a
//!   physical disk; the authorization is kept for a few minutes
//!   (`authorize.rs`), so reading a disk and then applying ask once. Uses `osascript … with administrator
//!   privileges`; the paths are passed as arguments and quoted by
//!   AppleScript, never put into a script or shell string by us.
//!
//! Later, with an Apple Developer account, a third way replaces
//! `Authorized`: a signed SMAppService launch daemon (the same binary in
//! `--daemon` mode) reached over XPC with the same `Request` and `Event`
//! messages. Only this file changes; `lib.rs` and the UI stay as they are.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File};
use std::io::Read;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use fusabit_helper::protocol::{Event, Request};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launch {
    Direct,
    Authorized,
}

/// How one Apply through the helper ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The helper ran; `completed` steps finished.
    Finished {
        completed: usize,
        error: Option<String>,
        needs_admin: bool,
    },
    /// The helper checked the request and refused it. Nothing ran.
    Refused(String),
    /// The user cancelled the administrator prompt. Nothing ran.
    Cancelled,
    /// The helper could not be started or ended without a report.
    Failed(String),
    /// A read-only task was stopped by the user: its result is not
    /// waited for (the helper finishes on its own; it only reads).
    Stopped,
}

/// `Contents/Helpers/fusabit-helper` in the app bundle; development builds
/// outside a bundle use the workspace's `target/debug/fusabit-helper`.
pub fn helper_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut candidates = Vec::new();
    if let Some(macos) = exe.parent() {
        candidates.push(macos.join("../Helpers/fusabit-helper"));
    }
    if cfg!(debug_assertions) {
        candidates.push(PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../target/debug/fusabit-helper"
        )));
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| p.canonicalize().ok())
        .ok_or_else(|| {
            "fusabit-helper is missing from the app (build it with `cargo build -p fusabit-helper`)."
                .to_string()
        })
}

/// A new folder only the user can open, removed when dropped.
struct WorkDir(PathBuf);

impl WorkDir {
    fn new() -> Result<WorkDir, String> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("fusabit-apply-{}-{nanos}", std::process::id()));
        DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        Ok(WorkDir(dir))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// The AppleScript for [`Launch::Authorized`]. Every value comes from
/// `argv`, so nothing we pass is ever parsed as script or shell code.
/// argv: the helper, its arguments, the prompt text (last).
const AUTHORIZED_SCRIPT: &[&str] = &[
    "on run argv",
    "set cmd to quoted form of item 1 of argv",
    "repeat with i from 2 to (count of argv) - 1",
    "set cmd to cmd & \" \" & quoted form of item i of argv",
    "end repeat",
    "do shell script cmd with prompt (last item of argv) with administrator privileges",
    "end run",
];

/// The helper's arguments, the same for every way of starting it (an
/// earlier version passed the bare paths through Authorization Services,
/// which the helper refused as bad arguments).
pub fn helper_args(request: &Path, events: &Path) -> Vec<OsString> {
    fusabit_helper::protocol::arguments(request, events)
}

fn command(launch: Launch, helper: &Path, args: &[OsString], prompt: &str) -> Command {
    match launch {
        Launch::Direct => {
            let mut c = Command::new(helper);
            c.args(args);
            c
        }
        Launch::Authorized => {
            let mut c = Command::new("/usr/bin/osascript");
            for line in AUTHORIZED_SCRIPT {
                c.arg("-e").arg(line);
            }
            c.arg(helper).args(args).arg(prompt);
            c
        }
    }
}

/// The exit code from the helper's last stdout line,
/// `fusabit-helper: exit <code>`.
pub fn exit_code_from(stdout: &str) -> Option<i32> {
    stdout
        .lines()
        .rev()
        .find_map(|l| l.trim().strip_prefix("fusabit-helper: exit "))
        .and_then(|c| c.trim().parse().ok())
}

/// The user pressed Cancel in the authorization prompt (AppleScript error
/// -128, "User canceled.").
pub fn is_cancelled(stderr: &str) -> bool {
    stderr.contains("(-128)") || stderr.to_ascii_lowercase().contains("user canceled")
}

/// Reads complete lines added to the events file since the last call.
struct EventReader {
    path: PathBuf,
    file: Option<File>,
    pending: Vec<u8>,
}

impl EventReader {
    fn poll(&mut self, on_event: &mut dyn FnMut(Event)) {
        if self.file.is_none() {
            self.file = File::open(&self.path).ok();
        }
        let Some(f) = self.file.as_mut() else { return };
        // Bytes, not text: a read may end inside a line (or a character).
        if f.read_to_end(&mut self.pending).is_err() {
            return;
        }
        while let Some(n) = self.pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=n).collect();
            match serde_json::from_slice::<Event>(&line) {
                Ok(ev) => on_event(ev),
                Err(e) => eprintln!("fusabit: unreadable helper event: {e}"),
            }
        }
    }
}

/// A helper that has been started.
enum Running {
    Process(std::process::Child, Option<std::thread::JoinHandle<String>>),
    /// Started as root by Authorization Services; the receiver gets the
    /// helper's stdout once it has exited.
    #[cfg(target_os = "macos")]
    Authorized(std::sync::mpsc::Receiver<String>, Option<String>),
}

impl Running {
    fn exited(&mut self) -> bool {
        match self {
            Running::Process(child, _) => !matches!(child.try_wait(), Ok(None)),
            #[cfg(target_os = "macos")]
            Running::Authorized(rx, out) => match rx.try_recv() {
                Ok(s) => {
                    *out = Some(s);
                    true
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => out.is_some(),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => true,
            },
        }
    }

    /// Its exit code (when known), and what it printed to stderr (when we
    /// can see it).
    fn finish(self) -> (Option<i32>, String) {
        match self {
            Running::Process(mut child, stderr) => (
                child.wait().ok().and_then(|s| s.code()),
                stderr.and_then(|t| t.join().ok()).unwrap_or_default(),
            ),
            #[cfg(target_os = "macos")]
            Running::Authorized(_, out) => (out.as_deref().and_then(exit_code_from), String::new()),
        }
    }
}

fn spawn(
    launch: Launch,
    helper: &Path,
    args: &[OsString],
    prompt: &str,
) -> Result<Running, Outcome> {
    let mut child = command(launch, helper, args, prompt)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Outcome::Failed(format!("could not start the helper: {e}")))?;
    // Small output; read on a thread so a full pipe never blocks the helper.
    let mut pipe = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(p) = pipe.as_mut() {
            let _ = p.read_to_string(&mut s);
        }
        s
    });
    Ok(Running::Process(child, Some(reader)))
}

/// Starts the helper: directly, or as an administrator. The first choice
/// for administrator rights is the system authorization prompt of the app
/// itself (Touch ID or password); only if macOS can't do that here, the
/// `osascript` prompt. `Err` is the final outcome when nothing was started.
fn start(
    launch: Launch,
    helper: &Path,
    request: &Path,
    events: &Path,
    prompt: &str,
) -> Result<Running, Outcome> {
    let args = helper_args(request, events);
    if launch == Launch::Direct {
        return spawn(launch, helper, &args, prompt);
    }
    #[cfg(target_os = "macos")]
    match crate::authorize::run_as_admin(helper, &args, prompt) {
        crate::authorize::Started::Running(rx) => return Ok(Running::Authorized(rx, None)),
        crate::authorize::Started::Cancelled => return Err(Outcome::Cancelled),
        crate::authorize::Started::Denied(why) => return Err(Outcome::Failed(why)),
        crate::authorize::Started::Unavailable(why) => {
            eprintln!("fusabit: {why}; using the osascript prompt instead");
        }
    }
    spawn(launch, helper, &args, prompt)
}

/// Runs `req` through the helper, calling `on_event` for every event as it
/// arrives. Blocks until the helper has exited.
///
/// `stop`: the user asked to stop. For an Apply, the helper is told (a
/// `stop` file in the request's private folder) and stops before its next
/// step; the current step always finishes. A read-only task is not waited
/// for: [`Outcome::Stopped`] at once.
pub fn run(
    req: &Request,
    launch: Launch,
    prompt: &str,
    stop: Option<&std::sync::atomic::AtomicBool>,
    on_event: &mut dyn FnMut(&Event),
) -> Outcome {
    let read_only = matches!(
        req.task,
        fusabit_helper::protocol::Task::Inspect | fusabit_helper::protocol::Task::Check { .. }
    );
    let stopping = || stop.is_some_and(|s| s.load(std::sync::atomic::Ordering::SeqCst));
    let helper = match helper_path() {
        Ok(p) => p,
        Err(e) => return Outcome::Failed(e),
    };
    let dir = match WorkDir::new() {
        Ok(d) => d,
        Err(e) => return Outcome::Failed(e),
    };
    let request = dir.0.join("request.json");
    let events = dir.0.join("events.jsonl");
    let json = match serde_json::to_vec(req) {
        Ok(j) => j,
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    if let Err(e) = fs::write(&request, json) {
        return Outcome::Failed(format!("could not write the request: {e}"));
    }

    let mut running = match start(launch, &helper, &request, &events, prompt) {
        Ok(r) => r,
        Err(done) => return done,
    };

    let mut reader = EventReader {
        path: events,
        file: None,
        pending: Vec::new(),
    };
    let last = std::cell::RefCell::new(None::<Event>);
    let started = std::cell::Cell::new(false);
    let mut handle = |ev: Event| {
        started.set(started.get() || matches!(ev, Event::Started { .. }));
        on_event(&ev);
        if matches!(ev, Event::Finished { .. } | Event::Refused { .. }) {
            *last.borrow_mut() = Some(ev);
        }
    };
    let began = std::time::Instant::now();
    let mut told = false;
    loop {
        reader.poll(&mut handle);
        if running.exited() {
            break;
        }
        if stopping() && !told {
            told = true;
            if read_only {
                // Nothing to wait for: it only reads. The folder is
                // removed once the helper has ended.
                std::thread::spawn(move || {
                    let mut running = running;
                    while !running.exited() {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    drop(dir);
                });
                return Outcome::Stopped;
            }
            if let Err(e) = File::create(dir.0.join("stop")) {
                eprintln!("fusabit: could not tell the helper to stop: {e}");
            }
        }
        // Started as root but never reported anything: it could not run.
        if matches!(running, Running::Authorized(..))
            && !started.get()
            && began.elapsed() > Duration::from_secs(120)
        {
            return Outcome::Failed("The helper did not start. Nothing was changed.".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    reader.poll(&mut handle);
    let (status, stderr) = running.finish();

    let (started, last) = (started.get(), last.into_inner());
    match last {
        Some(Event::Finished {
            completed,
            error,
            needs_admin,
        }) => Outcome::Finished {
            completed,
            error,
            needs_admin,
        },
        Some(Event::Refused { message }) => Outcome::Refused(message),
        _ if !started && launch == Launch::Authorized && is_cancelled(&stderr) => {
            Outcome::Cancelled
        }
        _ => {
            let log = fusabit_helper::log::path(
                launch == Launch::Authorized,
                std::env::var("HOME").ok().as_deref(),
            );
            Outcome::Failed(format!(
                "The helper ended without a report ({}). Nothing more is known here; the helper's log is {}.{}",
                status.map_or("exit code unknown".into(), |c| format!("exit code {c}")),
                log.display(),
                if stderr.trim().is_empty() { String::new() } else { format!("\n{}", stderr.trim()) }
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_a_cancelled_prompt() {
        assert!(is_cancelled(
            "0:220: execution error: User canceled. (-128)\n"
        ));
        assert!(!is_cancelled("0:220: execution error: The administrator user name or password was incorrect. (-60007)"));
    }

    #[test]
    fn authorized_launch_passes_values_as_arguments_only() {
        let c = command(
            Launch::Authorized,
            Path::new("/A/Fusabit Disks.app/Contents/Helpers/fusabit-helper"),
            &helper_args(
                Path::new("/t/x'; rm -rf / '/request.json"),
                Path::new("/t/e.jsonl"),
            ),
            "prompt",
        );
        let args: Vec<_> = c
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(c.get_program(), "/usr/bin/osascript");
        // The script lines are fixed; the values follow them unchanged.
        let n = AUTHORIZED_SCRIPT.len() * 2;
        let script: Vec<_> = args.iter().take(n).cloned().collect();
        assert!(script
            .iter()
            .all(|a| a == "-e" || AUTHORIZED_SCRIPT.contains(&a.as_str())));
        assert_eq!(
            &args[n..],
            [
                "/A/Fusabit Disks.app/Contents/Helpers/fusabit-helper",
                "--request",
                "/t/x'; rm -rf / '/request.json",
                "--events",
                "/t/e.jsonl",
                "prompt"
            ]
        );
    }

    /// Every way of starting the helper gives it the same arguments: the
    /// direct start, the osascript prompt and Authorization Services (which
    /// gets `helper_args` as its argv).
    #[test]
    fn every_launch_passes_request_and_events_flags() {
        let (r, e) = (Path::new("/t/request.json"), Path::new("/t/e.jsonl"));
        let want = ["--request", "/t/request.json", "--events", "/t/e.jsonl"];
        let args: Vec<_> = helper_args(r, e)
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, want);
        let direct = command(Launch::Direct, Path::new("/h"), &helper_args(r, e), "p");
        let direct: Vec<_> = direct
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(direct, want);
    }

    #[test]
    fn reads_the_exit_code_from_the_last_line() {
        assert_eq!(exit_code_from("fusabit-helper: exit 64\n"), Some(64));
        assert_eq!(exit_code_from("noise\nfusabit-helper: exit 0"), Some(0));
        assert_eq!(exit_code_from(""), None);
    }
}
