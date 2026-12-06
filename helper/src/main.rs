//! `fusabit-helper --request <file> --events <file>`
//!
//! Reads one [`Request`] (JSON) from the request file, checks it against
//! its own scan of the disks, runs it, and writes [`Event`]s as JSON lines
//! to the events file, which it creates (it must not exist yet). Started by
//! the app: as the user for disk images, as root through the macOS
//! authorization prompt for physical disks. Takes no other input: no shell
//! strings, no commands, no environment it relies on (only
//! `FUSABIT_IMAGES_ONLY=1`, which can make it stricter).
//!
//! Exit status: 0 when every step ran, 1 when a step failed, 2 when the
//! request was refused (nothing ran), 64 for bad arguments or files.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::process::ExitCode;

use fusabit_helper::protocol::{Event, Request, MAX_REQUEST_BYTES};
use fusabit_helper::{discover, execute, validate};

const O_NOFOLLOW: i32 = 0x0100; // macOS <sys/fcntl.h>

fn usage() -> ExitCode {
    eprintln!("usage: fusabit-helper --request <file> --events <file>");
    ExitCode::from(64)
}

fn read_request(path: &str) -> Result<Request, String> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW)
        .open(path)
        .map_err(|e| format!("open {path}: {e}"))?;
    let meta = f.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{path} is not a regular file"));
    }
    let mut text = String::new();
    f.take(MAX_REQUEST_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("read {path}: {e}"))?;
    if text.len() as u64 > MAX_REQUEST_BYTES {
        return Err(format!("{path} is too large"));
    }
    serde_json::from_str(&text).map_err(|e| format!("the request is not valid: {e}"))
}

/// A new file only (never an existing one, never through a link),
/// readable by the user who started the app.
fn create_events(path: &str) -> Result<File, String> {
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .custom_flags(O_NOFOLLOW)
        .mode(0o644)
        .open(path)
        .map_err(|e| format!("create {path}: {e}"))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (request, events) = match &args[..] {
        [a, r, b, e] if a == "--request" && b == "--events" => (r.as_str(), e.as_str()),
        _ => return usage(),
    };
    let mut out = match create_events(events) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("fusabit-helper: {e}");
            return ExitCode::from(64);
        }
    };
    let mut emit = |ev: Event| {
        if let Ok(mut line) = serde_json::to_string(&ev) {
            line.push('\n');
            let _ = out.write_all(line.as_bytes());
            let _ = out.flush();
        }
    };
    let refuse = |emit: &mut dyn FnMut(Event), message: String| {
        eprintln!("fusabit-helper: refused: {message}");
        emit(Event::Refused { message });
        ExitCode::from(2)
    };

    let req = match read_request(request) {
        Ok(r) => r,
        Err(e) => return refuse(&mut emit, e),
    };
    let policy = validate::policy(&req, std::env::var("FUSABIT_IMAGES_ONLY").ok().as_deref());
    let inv = match discover() {
        Ok(i) => i,
        Err(e) => return refuse(&mut emit, format!("Could not scan the disks: {e}")),
    };
    let ops = match validate::validate(&req, &inv, policy) {
        Ok(ops) => ops,
        Err(e) => return refuse(&mut emit, e),
    };
    let allowed: BTreeSet<String> = req.disks.iter().cloned().collect();
    let mut failed = false;
    execute::run(&ops, &allowed, policy, inv, &discover, &mut |ev| {
        if let Event::Finished { error: Some(_), .. } = &ev {
            failed = true;
        }
        emit(ev);
    });
    ExitCode::from(u8::from(failed))
}
