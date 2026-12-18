//! Starts `fusabit-helper.exe` for one Apply on Windows and reads its
//! progress: the Windows counterpart of `helper_client.rs`.
//!
//! - The request goes into a new private folder under
//!   `%LOCALAPPDATA%\Fusabit Disks\requests\`, created with an access list
//!   of its own (not inherited) that grants only this user, SYSTEM and
//!   Administrators; the helper checks exactly that (`files_windows.rs`).
//! - The helper is started elevated through UAC, once per Apply
//!   (`ShellExecuteExW` with the `runas` verb), also for disk images:
//!   writing to `\\.\PhysicalDriveN` needs administrator rights on
//!   Windows. Its arguments are the two file paths, quoted; nothing else.
//!   Declining the UAC prompt means the helper never ran.
//! - Its events are read from the events file as they appear; "Stop
//!   after this step" creates a `stop` file in the folder.

use std::ffi::c_void;
use std::fs::{self, File};
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use fusabit_helper::protocol::{Event, Request};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_CANCELLED, HANDLE, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenOwner, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_OWNER,
    TOKEN_QUERY,
};
use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcessToken, WaitForSingleObject,
};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};

/// How one Apply through the helper ended (as on the Mac).
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Finished {
        completed: usize,
        error: Option<String>,
        needs_admin: bool,
    },
    Refused(String),
    Cancelled,
    Failed(String),
    /// Stop pressed during a check (read-only): the app stopped waiting;
    /// the helper ends on its own.
    Stopped,
}

/// `fusabit-helper.exe` next to the app's executable (the install
/// folder); development builds also use the workspace's `target\debug`.
pub fn helper_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut candidates = Vec::new();
    if let Some(dir) = exe.parent() {
        candidates.push(dir.join("fusabit-helper.exe"));
    }
    if cfg!(debug_assertions) {
        candidates.push(PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            r"\..\..\target\debug\fusabit-helper.exe"
        )));
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .and_then(|p| p.canonicalize().ok())
        .ok_or_else(|| {
            "fusabit-helper.exe is missing from the app (build it with `cargo build -p fusabit-helper`)."
                .to_string()
        })
}

fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}

/// This user's SID as text (`S-1-5-21-…`).
/// The SID that owns what this process creates (the token's default
/// owner): the user, or, when the app runs elevated, the Administrators
/// group. The request folder grants it, and the helper requires the
/// folder's owner, SYSTEM and Administrators only, with the request owned
/// by the folder's owner; with the user's SID an elevated app's folder
/// (owned by Administrators) let "someone else" in and the helper refused
/// it (exit 64).
fn owner_sid() -> Result<String, String> {
    // SAFETY: our own token, queried into our own buffer, closed here.
    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err("could not read this user's identity".into());
        }
        let mut buf = vec![0u64; 64];
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenOwner,
            buf.as_mut_ptr() as *mut c_void,
            (buf.len() * 8) as u32,
            &mut len,
        ) != 0;
        CloseHandle(token);
        if !ok {
            return Err("could not read this user's identity".into());
        }
        let owner = &*(buf.as_ptr() as *const TOKEN_OWNER);
        let mut s: windows_sys::core::PWSTR = std::ptr::null_mut();
        if ConvertSidToStringSidW(owner.Owner, &mut s) == 0 {
            return Err("could not read this user's identity".into());
        }
        let mut n = 0;
        while *s.add(n) != 0 {
            n += 1;
        }
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s as *mut c_void);
        Ok(text)
    }
}

/// A new private folder for one request, removed when dropped.
struct WorkDir(PathBuf);

/// The private folder of the request the helper is running now, if any:
/// quitting the app asks it to stop after its current step
/// ([`stop_running`]).
static RUNNING: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

/// The app is quitting: a running helper is asked to stop after the step
/// it is on (never during one: a format, resize or move is never cut
/// off), exactly like "Stop after this step". A read-only check ends on
/// its own.
pub fn stop_running() {
    let dir = RUNNING.lock().map(|g| g.clone()).unwrap_or(None);
    if let Some(dir) = dir {
        if let Err(e) = File::create(dir.join("stop")) {
            eprintln!("fusabit: could not tell the helper to stop: {e}");
        }
    }
}

/// Clears [`RUNNING`] when the run ends, however it ends.
struct Running;
impl Drop for Running {
    fn drop(&mut self) {
        if let Ok(mut g) = RUNNING.lock() {
            *g = None;
        }
    }
}

impl WorkDir {
    fn new() -> Result<WorkDir, String> {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or("LOCALAPPDATA is not set")?
            .join(r"Fusabit Disks\requests");
        fs::create_dir_all(&base)
            .map_err(|e| format!("could not create {}: {e}", base.display()))?;
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = base.join(format!("apply-{}-{nanos}", std::process::id()));
        // Protected (not inherited): only its owner (this user, or
        // Administrators when elevated), SYSTEM, Administrators.
        let owner = owner_sid()?;
        let sddl = format!("O:{owner}D:P(A;OICI;FA;;;{owner})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
        let sddl_w = wide(std::ffi::OsStr::new(&sddl));
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        // SAFETY: a valid wide string; the descriptor is allocated for us
        // and freed below.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_w.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        } != 0;
        if !ok {
            return Err("could not describe the request folder's permissions".into());
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let path_w = wide(dir.as_os_str());
        // SAFETY: valid path and security attributes.
        let created = unsafe { CreateDirectoryW(path_w.as_ptr(), &sa) } != 0;
        // SAFETY: allocated by the conversion above.
        unsafe { LocalFree(sd) };
        if !created {
            return Err(format!(
                "could not create {}: {}",
                dir.display(),
                std::io::Error::last_os_error()
            ));
        }
        Ok(WorkDir(dir))
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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

/// One argument for the command line, quoted the way Windows splits it
/// (our own paths: no quotes inside, backslashes before the closing
/// quote doubled).
fn quote(arg: &Path) -> Result<String, String> {
    let s = arg.to_str().ok_or("the request path is not valid text")?;
    if s.contains('"') {
        return Err("the request path contains a quote".into());
    }
    let trailing = s.len() - s.trim_end_matches('\\').len();
    Ok(format!("\"{s}{}\"", "\\".repeat(trailing)))
}

/// Starts the helper elevated through UAC. `Err(Outcome::Cancelled)`
/// when the user declined.
fn start(helper: &Path, request: &Path, events: &Path) -> Result<HANDLE, Outcome> {
    let params = format!(
        "--request {} --events {}",
        quote(request).map_err(Outcome::Failed)?,
        quote(events).map_err(Outcome::Failed)?
    );
    let verb = wide(std::ffi::OsStr::new("runas"));
    let file = wide(helper.as_os_str());
    let params_w = wide(std::ffi::OsStr::new(&params));
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params_w.as_ptr();
    info.nShow = 0; // SW_HIDE
                    // SAFETY: the structure and every string it points to live until the
                    // call returns.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        // SAFETY: no arguments.
        let err = unsafe { GetLastError() };
        return Err(if err == ERROR_CANCELLED {
            Outcome::Cancelled
        } else {
            Outcome::Failed(format!(
                "could not start the helper: {}",
                std::io::Error::from_raw_os_error(err as i32)
            ))
        });
    }
    if info.hProcess.is_null() {
        return Err(Outcome::Failed("the helper did not start".into()));
    }
    Ok(info.hProcess)
}

/// Runs `req` through the helper (elevated), calling `on_event` for every
/// event as it arrives. Blocks until the helper has exited. `stop`: "Stop
/// after this step" (the helper stops before its next step).
pub fn run(
    req: &Request,
    stop: Option<&std::sync::atomic::AtomicBool>,
    on_event: &mut dyn FnMut(&Event),
) -> Outcome {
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
    let process = match start(&helper, &request, &events) {
        Ok(h) => h,
        Err(done) => return done,
    };
    if let Ok(mut g) = RUNNING.lock() {
        *g = Some(dir.0.clone());
    }
    let _running = Running;

    let mut reader = EventReader {
        path: events,
        file: None,
        pending: Vec::new(),
    };
    let mut last = None::<Event>;
    let mut handle = |ev: Event| {
        on_event(&ev);
        if matches!(ev, Event::Finished { .. } | Event::Refused { .. }) {
            last = Some(ev);
        }
    };
    let mut told = false;
    loop {
        reader.poll(&mut handle);
        // SAFETY: the process handle from ShellExecuteExW.
        if unsafe { WaitForSingleObject(process, 100) } != WAIT_TIMEOUT {
            break;
        }
        if stopping() && matches!(req.task, fusabit_helper::protocol::Task::Check { .. }) {
            // SAFETY: the process handle; the helper only reads and ends
            // on its own.
            unsafe { CloseHandle(process) };
            return Outcome::Stopped;
        }
        if stopping() && !told {
            told = true;
            if let Err(e) = File::create(dir.0.join("stop")) {
                eprintln!("fusabit: could not tell the helper to stop: {e}");
            }
        }
    }
    std::thread::sleep(Duration::from_millis(50));
    reader.poll(&mut handle);
    let mut code = 0u32;
    // SAFETY: the process handle, closed right after.
    let have_code = unsafe { GetExitCodeProcess(process, &mut code) } != 0;
    // SAFETY: as above.
    unsafe { CloseHandle(process) };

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
        _ => {
            let log = fusabit_helper::log::path(true, None);
            Outcome::Failed(format!(
                "The helper ended without a report ({}). Nothing more is known here; the helper's log is {}.",
                if have_code { format!("exit code {code}") } else { "exit code unknown".into() },
                log.display(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_quoted_for_windows() {
        assert_eq!(
            quote(Path::new(r"C:\Users\A B\x.json")).unwrap(),
            r#""C:\Users\A B\x.json""#
        );
        assert_eq!(quote(Path::new(r"C:\dir\")).unwrap(), r#""C:\dir\\""#);
        assert!(quote(Path::new("C:\\a\"b")).is_err());
    }

    #[test]
    fn the_request_folder_passes_the_helpers_checks() {
        let dir = WorkDir::new().unwrap();
        let (r, e) = (dir.0.join("request.json"), dir.0.join("events.jsonl"));
        fs::write(
            &r,
            br#"{"version":1,"disks":["PhysicalDrive9"],"operations":[]}"#,
        )
        .unwrap();
        let w = fusabit_helper::files::work_dir(&r, &e).unwrap();
        assert_eq!(
            fusabit_helper::files::read_request(&w, &r).unwrap().disks,
            ["PhysicalDrive9"]
        );
    }
}
