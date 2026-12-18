//! `fusabit-helper --request <file> --events <file>`
//!
//! Reads one [`Request`] (JSON) from the request file, checks it against
//! its own scan of the disks, runs it, and writes [`Event`]s as JSON lines
//! to the events file, which it creates (it must not exist yet). Both files
//! must be in one private folder (see `files.rs`). Started by the app: as
//! the user for disk images, as root through the macOS authorization prompt
//! for physical disks. Takes no other input: no shell strings, no commands,
//! no environment it relies on (only `FUSABIT_IMAGES_ONLY=1`, which can make
//! it stricter).
//!
//! Every run is logged (`log.rs`). The last line on stdout is always
//! `fusabit-helper: exit <code>`: started through Authorization Services
//! the app has no other way to learn the exit code.
//!
//! Exit status: 0 when every step ran, 1 when a step failed, 2 when the
//! request was refused (nothing ran), 64 for bad arguments or files.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::process::ExitCode;

use fusabit_helper::log::{self, Log};
use fusabit_helper::protocol::{Event, Task};
use fusabit_helper::{discover, discover_disks, execute, files, inspect, moves, validate};

#[cfg(unix)]
extern "C" {
    fn getuid() -> u32;
    fn geteuid() -> u32;
    fn setuid(uid: u32) -> i32;
}

/// Windows: whether this process runs elevated (UAC), the counterpart of
/// root on the Mac: it decides where the log and move records are kept.
#[cfg(windows)]
fn elevated() -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    let mut token: HANDLE = std::ptr::null_mut();
    // SAFETY: our own process's token, queried and closed here.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut e = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            &mut e as *mut _ as *mut core::ffi::c_void,
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        ) != 0;
        CloseHandle(token);
        ok && e.TokenIsElevated != 0
    }
}

static ROOT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const USAGE: &str = "usage: fusabit-helper --request <file> --events <file> | --version";

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let version = fusabit_helper::VERSION;
    // Before anything else (no log, no checks): which helper this is.
    if args == ["--version"] {
        println!("fusabit-helper {version}");
        return ExitCode::SUCCESS;
    }
    // Authorization Services starts tools with only the effective user id
    // set to root; make the real one root too, so every tool we start
    // (diskutil, mke2fs, ...) sees a plain root process.
    #[cfg(unix)]
    // SAFETY: plain system calls without pointers.
    let (uid, euid) = unsafe { (getuid(), geteuid()) };
    #[cfg(unix)]
    if euid == 0 && uid != 0 {
        // SAFETY: as above.
        unsafe { setuid(0) };
    }
    #[cfg(unix)]
    let root = euid == 0;
    // Windows: "root" is an elevated process; there is no user id.
    #[cfg(windows)]
    let root = elevated();
    #[cfg(windows)]
    let (uid, euid) = (u32::from(!root), u32::from(!root));
    ROOT.store(root, std::sync::atomic::Ordering::Relaxed);
    let mut log = Log::open(log::path(root, std::env::var("HOME").ok().as_deref()));
    // First on stdout and in the log: which helper this run is.
    println!("fusabit-helper {version}");
    log.line(&format!(
        "start: fusabit-helper {version}, uid {uid}, euid {euid}, arguments {args:?}"
    ));

    let code = run(&args, uid, &mut log);

    log.line(&format!("exit {code}"));
    println!("fusabit-helper: exit {code}");
    let _ = std::io::stdout().flush();
    ExitCode::from(code)
}

fn run(args: &[String], invoker: u32, log: &mut Log) -> u8 {
    let (request, events) = match args {
        [a, r, b, e] if a == "--request" && b == "--events" => (Path::new(r), Path::new(e)),
        _ => {
            eprintln!("{USAGE}");
            log.line(&format!("bad arguments; {USAGE}"));
            return 64;
        }
    };
    #[cfg(windows)]
    let _ = invoker;
    #[cfg(windows)]
    let dir = files::work_dir(request, events);
    #[cfg(unix)]
    let dir = files::work_dir(request, events, Some(invoker));
    let dir = match dir {
        Ok(d) => d,
        Err(e) => {
            eprintln!("fusabit-helper: {e}");
            log.line(&format!("refused the files: {e}"));
            return 64;
        }
    };
    let mut out = match files::create_events(&dir, events) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("fusabit-helper: {e}");
            log.line(&format!("could not create the events file: {e}"));
            return 64;
        }
    };
    let mut emit = |log: &mut Log, ev: Event| {
        match &ev {
            Event::Started { steps } => {
                log.line(&format!("checks passed; running {steps} step(s)"))
            }
            Event::Step { step, state } => log.line(&format!("step {}: {state:?}", step + 1)),
            Event::Command { command } => log.line(&format!("run: {command}")),
            Event::Changed { step, change } => {
                log.line(&format!("step {}: changed: {change}", step + 1))
            }
            Event::Progress { step, done, total } => {
                if done == total {
                    log.line(&format!(
                        "step {}: copied and verified {total} bytes",
                        step + 1
                    ))
                }
            }
            Event::Note { message } => log.line(&format!("note: {message}")),
            Event::Disconnected {
                step,
                disk,
                resumable,
            } => log.line(&format!(
                "step {}: {disk} disappeared (disconnected){}",
                step + 1,
                if *resumable {
                    "; the move's progress is recorded"
                } else {
                    ""
                }
            )),
            Event::Stopped { completed } => {
                log.line(&format!("stopped by the user after {completed} step(s)"))
            }
            Event::InUse { items } => {
                for i in items {
                    log.line(&format!(
                        "in use: {} ({}) by {}",
                        i.partition,
                        i.name,
                        if i.apps.is_empty() {
                            "an unknown app".into()
                        } else {
                            i.apps.join(", ")
                        }
                    ))
                }
            }
            Event::Refused { message } => log.line(&format!("refused: {message}")),
            Event::Details {
                partitions, disk, ..
            } => log.line(&format!(
                "read the details of {} partition(s){}",
                partitions.len(),
                disk.as_ref().map_or(String::new(), |d| format!(" of {d}"))
            )),
            Event::Checked { items, .. } => {
                for i in items {
                    log.line(&format!(
                        "checked {}: {:?}: {}",
                        i.name, i.status, i.message
                    ))
                }
            }
            Event::Finished {
                completed, error, ..
            } => log.line(&format!(
                "finished: {completed} step(s) done{}",
                error
                    .as_ref()
                    .map_or(String::new(), |e| format!("; error: {e}"))
            )),
        }
        if let Ok(mut line) = serde_json::to_string(&ev) {
            line.push('\n');
            let _ = out.write_all(line.as_bytes());
            let _ = out.flush();
        }
    };
    let mut refuse = |log: &mut Log, message: String| {
        eprintln!("fusabit-helper: refused: {message}");
        emit(log, Event::Refused { message });
        2
    };

    let req = match files::read_request(&dir, request) {
        Ok(r) => r,
        Err(e) => return refuse(log, e),
    };
    log.line(&format!(
        "request: {:?}, disks {:?}, {} operation(s), imagesOnly {}",
        req.task,
        req.disks,
        req.operations.len(),
        req.images_only
    ));
    let policy = validate::policy(&req, std::env::var("FUSABIT_IMAGES_ONLY").ok().as_deref());
    // Windows: drive letters and automount an earlier run could not put
    // back (it ended without restoring them) are put back first, with
    // temporary drive letters and mount folders a crash left.
    #[cfg(windows)]
    if ROOT.load(std::sync::atomic::Ordering::Relaxed) {
        fusabit_disk_io::winguard::recover(&fusabit_helper::execute::guard_dir());
        fusabit_disk_io::winletter::sweep_mount_folders();
    }
    #[allow(unused_mut)]
    let mut inv = match discover() {
        Ok(i) => i,
        Err(e) => return refuse(log, format!("Could not scan the disks: {e}")),
    };
    // Windows: FAT's real resize limits on the disks the request names,
    // so the queue is planned against them.
    #[cfg(windows)]
    fusabit_disk_io::winprobe::enrich_fat(&mut inv, &req.disks);

    // Interrupted moves: kept on this Mac (root: for physical disks; the
    // user: for disk images), never on the disk being changed.
    let moves_dir = moves::dir(
        ROOT.load(std::sync::atomic::Ordering::Relaxed),
        std::env::var("HOME").ok().as_deref(),
    );
    fusabit_disk_io::journal::set_dir(moves_dir.clone());
    let records = moves::load_all(&moves_dir);

    // Mount, unmount or eject now (Windows: drive letters and ejecting
    // need administrator rights). One disk, nothing queued.
    if matches!(req.task, Task::Mount { .. } | Task::Eject) {
        let d = match validate::validate_one_disk_change(&req, &inv, policy) {
            Ok(d) => d,
            Err(e) => return refuse(log, e),
        };
        let id = d.id.clone();
        emit(log, Event::Started { steps: 1 });
        let result = match &req.task {
            Task::Mount { partition, mount } => {
                fusabit_helper::release::set_mounted(&inv, &id, partition, *mount, policy)
            }
            _ => fusabit_helper::release::eject(&inv, &id, policy),
        };
        let error = match result {
            Ok(in_use) if in_use.is_empty() => None,
            Ok(in_use) => {
                emit(log, Event::InUse { items: in_use });
                Some("Nothing was changed: a partition is in use.".to_string())
            }
            Err(e) => Some(e),
        };
        let failed = error.is_some();
        emit(
            log,
            Event::Finished {
                completed: usize::from(!failed),
                error,
                needs_admin: false,
            },
        );
        return u8::from(failed);
    }

    // Finish or forget an interrupted move: one disk, which must match
    // the record.
    if matches!(req.task, Task::ResumeMove | Task::DiscardMove) {
        let d = match validate::validate_one_disk_change(&req, &inv, policy) {
            Ok(d) => d,
            Err(e) => return refuse(log, e),
        };
        let Some(rec) = moves::pending_for(&records, d).cloned() else {
            return refuse(log, format!("{} has no interrupted move.", d.id));
        };
        log.line(&format!(
            "interrupted move of {} ({} bytes from byte {} to byte {}) on {}",
            rec.name, rec.len, rec.from, rec.to, d.id
        ));
        if req.task == Task::DiscardMove {
            emit(log, Event::Started { steps: 1 });
            moves::remove(&moves_dir, &rec);
            emit(
                log,
                Event::Finished {
                    completed: 1,
                    error: None,
                    needs_admin: false,
                },
            );
            return 0;
        }
        let id = d.id.clone();
        let mut failed = false;
        let disks = vec![id.clone()];
        let scan = |detail| discover_disks(&disks, detail);
        execute::resume(&rec, &id, policy, inv, &scan, &moves_dir, &mut |ev| {
            if let Event::Finished { error: Some(_), .. } = &ev {
                failed = true;
            }
            emit(log, ev);
        });
        return u8::from(failed);
    }

    // "Identify partition types": read-only, every disk named; what the
    // scan above read from each partition (as administrator), per disk.
    if req.task == Task::Identify {
        let disks = match validate::validate_identify(&req, &inv) {
            Ok(d) => d,
            Err(e) => return refuse(log, e),
        };
        emit(log, Event::Started { steps: 1 });
        for d in disks {
            emit(
                log,
                Event::Details {
                    partitions: inspect::details(d),
                    disk: Some(d.id.clone()),
                    empty_mbr: false,
                },
            );
        }
        emit(
            log,
            Event::Finished {
                completed: 1,
                error: None,
                needs_admin: false,
            },
        );
        return 0;
    }

    // Read-only tasks: one disk, nothing written.
    if req.task != Task::Apply {
        let root = ROOT.load(std::sync::atomic::Ordering::Relaxed);
        let d = match validate::validate_read(&req, &inv, root) {
            Ok(d) => d,
            Err(e) => return refuse(log, e),
        };
        emit(log, Event::Started { steps: 1 });
        let error = match &req.task {
            Task::Inspect => {
                emit(
                    log,
                    Event::Details {
                        partitions: inspect::details(d),
                        disk: None,
                        empty_mbr: false,
                    },
                );
                None
            }
            Task::Check { partition } => match inspect::check(d, partition.as_deref(), policy) {
                Ok((items, disk_repairable)) => {
                    emit(
                        log,
                        Event::Checked {
                            items,
                            disk_repairable,
                        },
                    );
                    // Windows: what was read as administrator (APFS and
                    // HFS+ names and space), for the app's later scans.
                    if cfg!(windows) {
                        emit(
                            log,
                            Event::Details {
                                partitions: inspect::details(d),
                                disk: Some(d.id.clone()),
                                empty_mbr: false,
                            },
                        );
                    }
                    None
                }
                Err(e) => Some(e),
            },
            Task::Apply
            | Task::ResumeMove
            | Task::DiscardMove
            | Task::Mount { .. }
            | Task::Eject
            | Task::Identify => unreachable!(),
        };
        let failed = error.is_some();
        emit(
            log,
            Event::Finished {
                completed: usize::from(!failed),
                error,
                needs_admin: false,
            },
        );
        return u8::from(failed);
    }

    let t = std::time::Instant::now();
    let validated = validate::validate(&req, &inv, policy);
    log::time("validate the request", t);
    let ops = match validated {
        Ok(ops) => ops,
        Err(e) => return refuse(log, e),
    };
    // A disk with an interrupted move takes no other change until the move
    // is finished or discarded.
    for id in &req.disks {
        if let Some(d) = inv.disks.iter().find(|d| &d.id == id) {
            if let Some(rec) = moves::pending_for(&records, d) {
                return refuse(
                    log,
                    format!(
                        "{id} has an interrupted move of {}. Resume it or discard it first. Nothing was changed.",
                        rec.name
                    ),
                );
            }
        }
    }
    // "Stop after this step": the app creates this file in the private
    // folder of the request.
    let stop_file = dir.path.join("stop");
    let stop = || stop_file.symlink_metadata().is_ok();
    let allowed: BTreeSet<String> = req.disks.iter().cloned().collect();
    let mut failed = false;
    let disks: Vec<String> = allowed.iter().cloned().collect();
    let scan = |detail| discover_disks(&disks, detail);
    execute::run(
        &ops,
        &allowed,
        policy,
        inv,
        &scan,
        &stop,
        &moves_dir,
        &mut |ev| {
            if let Event::Finished { error: Some(_), .. } = &ev {
                failed = true;
            }
            emit(log, ev);
        },
    );
    u8::from(failed)
}
