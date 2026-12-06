//! Starts `fusabit-helper` for one Apply and reads its progress.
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
//!   authorization prompt (password or Touch ID), once per Apply, when the
//!   plan touches a physical disk. Uses `osascript … with administrator
//!   privileges`; the paths are passed as arguments and quoted by
//!   AppleScript, never put into a script or shell string by us.
//!
//! Later, with an Apple Developer account, a third way replaces
//! `Authorized`: a signed SMAppService launch daemon (the same binary in
//! `--daemon` mode) reached over XPC with the same `Request` and `Event`
//! messages. Only this file changes; `lib.rs` and the UI stay as they are.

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
const AUTHORIZED_SCRIPT: &[&str] = &[
    "on run argv",
    "set cmd to (quoted form of item 1 of argv) & \" --request \" & (quoted form of item 2 of argv) & \" --events \" & (quoted form of item 3 of argv)",
    "do shell script cmd with prompt (item 4 of argv) with administrator privileges",
    "end run",
];

fn command(launch: Launch, helper: &Path, request: &Path, events: &Path, prompt: &str) -> Command {
    match launch {
        Launch::Direct => {
            let mut c = Command::new(helper);
            c.arg("--request").arg(request).arg("--events").arg(events);
            c
        }
        Launch::Authorized => {
            let mut c = Command::new("/usr/bin/osascript");
            for line in AUTHORIZED_SCRIPT {
                c.arg("-e").arg(line);
            }
            c.arg(helper).arg(request).arg(events).arg(prompt);
            c
        }
    }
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
    /// Started as root by Authorization Services; the receiver says when
    /// it has exited.
    #[cfg(target_os = "macos")]
    Authorized(std::sync::mpsc::Receiver<()>),
}

impl Running {
    fn exited(&mut self) -> bool {
        match self {
            Running::Process(child, _) => !matches!(child.try_wait(), Ok(None)),
            #[cfg(target_os = "macos")]
            Running::Authorized(rx) => {
                !matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty))
            }
        }
    }

    /// How it ended, and what it printed to stderr (when we can see it).
    fn finish(self) -> (String, String) {
        match self {
            Running::Process(mut child, stderr) => {
                let status = child
                    .wait()
                    .map_or("unknown status".into(), |s| s.to_string());
                (
                    status,
                    stderr.and_then(|t| t.join().ok()).unwrap_or_default(),
                )
            }
            #[cfg(target_os = "macos")]
            Running::Authorized(_) => ("started with administrator rights".into(), String::new()),
        }
    }
}

fn spawn(
    launch: Launch,
    helper: &Path,
    request: &Path,
    events: &Path,
    prompt: &str,
) -> Result<Running, Outcome> {
    let mut child = command(launch, helper, request, events, prompt)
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
    if launch == Launch::Direct {
        return spawn(launch, helper, request, events, prompt);
    }
    #[cfg(target_os = "macos")]
    match crate::authorize::run_as_admin(helper, &[request, events], prompt) {
        crate::authorize::Started::Running(rx) => return Ok(Running::Authorized(rx)),
        crate::authorize::Started::Cancelled => return Err(Outcome::Cancelled),
        crate::authorize::Started::Denied(why) => return Err(Outcome::Failed(why)),
        crate::authorize::Started::Unavailable(why) => {
            eprintln!("fusabit: {why}; using the osascript prompt instead");
        }
    }
    spawn(launch, helper, request, events, prompt)
}

/// Runs `req` through the helper, calling `on_event` for every event as it
/// arrives. Blocks until the helper has exited.
pub fn run(
    req: &Request,
    launch: Launch,
    prompt: &str,
    on_event: &mut dyn FnMut(&Event),
) -> Outcome {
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
    loop {
        reader.poll(&mut handle);
        if running.exited() {
            break;
        }
        // Started as root but never reported anything: it could not run.
        if matches!(running, Running::Authorized(_))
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
        _ => Outcome::Failed(format!(
            "The helper ended without a report ({status}). {}",
            stderr.trim()
        )),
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
            Path::new("/t/x'; rm -rf / '/request.json"),
            Path::new("/t/e.jsonl"),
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
                "/t/x'; rm -rf / '/request.json",
                "/t/e.jsonl",
                "prompt"
            ]
        );
    }
}
