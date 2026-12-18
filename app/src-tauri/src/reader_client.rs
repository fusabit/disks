//! Windows: asks the read-only reader service (`fusabit-reader.exe`,
//! service `FusabitDisksReader`, installed with the app) which file
//! system each unmounted partition holds that Windows can't read, so the
//! app (no administrator rights) shows ext4, HFS+, APFS, … at every scan
//! instead of "Unknown", with no UAC prompt.
//!
//! The app only talks to the service's own process: before it sends
//! anything it checks that the pipe's server is the process the service
//! control manager says runs `FusabitDisksReader`, and it connects at the
//! identification level only (the service can't act as the user). What
//! comes back only ever fills in a partition that still has the start
//! and size it was asked about (`core::reader::apply_answer`); every
//! change still goes through the helper, which reads everything again.
//!
//! Every request, its raw answer and whether the app used it (or why not)
//! goes to `%LOCALAPPDATA%\Fusabit Disks\Logs\reader.log` ([`log_path`],
//! rotated at 1 MB); `fusabit-disks.exe --ask-reader <disk number>
//! [start]` asks the service from the command line ([`ask_cli`]).

use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use fusabit_core::identify::needs_reading;
use fusabit_core::reader::{
    answer_verdict, apply_answer, ReadAnswer, ReadRequest, CLIENT_ACCESS, MAX_ANSWER_BYTES,
    PIPE_NAME, SERVICE_NAME,
};
use fusabit_core::{Inventory, Partition};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, ERROR_SERVICE_DOES_NOT_EXIST,
    HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, OPEN_EXISTING, SECURITY_IDENTIFICATION, SECURITY_SQOS_PRESENT,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeServerProcessId, WaitNamedPipeW};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceConfigW, QueryServiceStatusEx,
    StartServiceW, QUERY_SERVICE_CONFIGW, SC_HANDLE, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO,
    SERVICE_DISABLED, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START,
    SERVICE_START_PENDING, SERVICE_STATUS_PROCESS,
};

/// Why the service could not be asked (for the app's one quiet note).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    NotInstalled,
    Disabled,
    NotRunning,
    /// It runs, but did not answer as it should.
    NoAnswer(String),
}

impl Unavailable {
    /// The quiet note the app shows once: what happened, and the button.
    pub fn note(&self) -> String {
        let why = match self {
            Unavailable::NotInstalled => {
                "the Fusabit Disks Partition Reader service is not installed"
            }
            Unavailable::Disabled => "the Fusabit Disks Partition Reader service is disabled",
            Unavailable::NotRunning => "the Fusabit Disks Partition Reader service is not running",
            Unavailable::NoAnswer(_) => "the Fusabit Disks Partition Reader service did not answer",
        };
        format!(
            "Partitions Windows can't read are shown as Unknown: {why}. Disk → Identify Partition Types reads them once, with administrator rights."
        )
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// The reader log: `%LOCALAPPDATA%\Fusabit Disks\Logs\reader.log`.
pub fn log_path() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|d| PathBuf::from(d).join(r"Fusabit Disks\Logs\reader.log"))
}

const LOG_LIMIT: u64 = 1024 * 1024;

/// One line in the reader log (best effort: a log that can't be written
/// never stops a scan). Rotated to `reader.log.1` at 1 MB.
pub fn log(text: &str) {
    let Some(path) = log_path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > LOG_LIMIT) {
        let _ = std::fs::rename(&path, path.with_extension("log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(
            f,
            "{} [{}] {text}",
            fusabit_helper::log::now_utc(),
            std::process::id()
        );
    }
}

/// "error 5: Access is denied." for a Windows error code.
fn os_error(code: u32) -> String {
    format!(
        "error {code}: {}",
        std::io::Error::from_raw_os_error(code as i32)
            .to_string()
            .split(" (os error")
            .next()
            .unwrap_or_default()
    )
}

struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        // SAFETY: a handle we opened.
        unsafe { CloseServiceHandle(self.0) };
    }
}

struct Pipe(HANDLE);
impl Drop for Pipe {
    fn drop(&mut self) {
        // SAFETY: a handle we opened.
        unsafe { CloseHandle(self.0) };
    }
}

fn status(svc: &Sc) -> Option<SERVICE_STATUS_PROCESS> {
    // SAFETY: plain data, filled in by the call.
    let mut st: SERVICE_STATUS_PROCESS = unsafe { std::mem::zeroed() };
    let mut need = 0u32;
    // SAFETY: our handle; the buffer is one SERVICE_STATUS_PROCESS.
    let ok = unsafe {
        QueryServiceStatusEx(
            svc.0,
            SC_STATUS_PROCESS_INFO,
            &mut st as *mut _ as *mut u8,
            size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut need,
        )
    } != 0;
    ok.then_some(st)
}

fn disabled(svc: &Sc) -> bool {
    let mut need = 0u32;
    // SAFETY: asks for the size only.
    unsafe { QueryServiceConfigW(svc.0, std::ptr::null_mut(), 0, &mut need) };
    if need == 0 || need > 64 * 1024 {
        return false;
    }
    let mut buf = vec![0u64; (need as usize).div_ceil(8)];
    // SAFETY: a buffer of at least `need` bytes, 8-byte aligned.
    let ok = unsafe {
        QueryServiceConfigW(
            svc.0,
            buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW,
            (buf.len() * 8) as u32,
            &mut need,
        )
    } != 0;
    // SAFETY: filled in by the call above.
    ok && unsafe { (*(buf.as_ptr() as *const QUERY_SERVICE_CONFIGW)).dwStartType }
        == SERVICE_DISABLED
}

/// The process id of the running service; starts it first when it is
/// stopped and the user may start it (the installer allows that; it only
/// reads), waiting up to 5 s.
pub fn service_pid() -> Result<u32, Unavailable> {
    // SAFETY: local machine, connect right only.
    let scm = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        // SAFETY: no arguments.
        log(&format!(
            "could not open the service manager ({})",
            os_error(unsafe { GetLastError() })
        ));
        return Err(Unavailable::NotRunning);
    }
    let scm = Sc(scm);
    let name = wide(SERVICE_NAME);
    let open = |access: u32| {
        // SAFETY: our SCM handle and a valid wide string.
        let h = unsafe { OpenServiceW(scm.0, name.as_ptr(), access) };
        if h.is_null() {
            // SAFETY: no arguments; read before anything else can set it.
            return Err(unsafe { GetLastError() });
        }
        Ok(Sc(h))
    };
    let query = SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG;
    let svc = match open(query | SERVICE_START) {
        Ok(s) => s,
        Err(ERROR_ACCESS_DENIED) => open(query).map_err(|e| {
            log(&format!(
                "could not open the service {SERVICE_NAME} ({})",
                os_error(e)
            ));
            Unavailable::NotRunning
        })?,
        Err(ERROR_SERVICE_DOES_NOT_EXIST) => {
            log(&format!("the service {SERVICE_NAME} is not installed"));
            return Err(Unavailable::NotInstalled);
        }
        Err(e) => {
            log(&format!(
                "could not open the service {SERVICE_NAME} ({})",
                os_error(e)
            ));
            return Err(Unavailable::NotRunning);
        }
    };
    let Some(st) = status(&svc) else {
        // SAFETY: no arguments.
        log(&format!(
            "could not read the service's state ({})",
            os_error(unsafe { GetLastError() })
        ));
        return Err(Unavailable::NotRunning);
    };
    if st.dwCurrentState == SERVICE_RUNNING && st.dwProcessId != 0 {
        return Ok(st.dwProcessId);
    }
    if disabled(&svc) {
        log(&format!("the service {SERVICE_NAME} is disabled"));
        return Err(Unavailable::Disabled);
    }
    if st.dwCurrentState != SERVICE_START_PENDING {
        log(&format!(
            "starting the service {SERVICE_NAME} (state {})",
            st.dwCurrentState
        ));
        // SAFETY: our handle; no arguments for the service.
        if unsafe { StartServiceW(svc.0, 0, std::ptr::null()) } == 0 {
            // SAFETY: no arguments.
            log(&format!(
                "could not start the service ({})",
                os_error(unsafe { GetLastError() })
            ));
            return Err(Unavailable::NotRunning);
        }
    }
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        std::thread::sleep(Duration::from_millis(100));
        match status(&svc) {
            Some(st) if st.dwCurrentState == SERVICE_RUNNING && st.dwProcessId != 0 => {
                return Ok(st.dwProcessId)
            }
            Some(st) if st.dwCurrentState == SERVICE_START_PENDING => {}
            _ => break,
        }
    }
    log("the service did not reach the running state within 5 s");
    Err(Unavailable::NotRunning)
}

/// Connects to the service's pipe, and only if its server is `pid`.
fn connect(pid: u32) -> Result<Pipe, String> {
    let name = wide(PIPE_NAME);
    for _ in 0..3 {
        // SAFETY: a valid wide string; identification level only, so the
        // server can't act as this user. Exactly the rights the pipe grants
        // users (`CLIENT_ACCESS`): generic read/write is refused.
        let h = unsafe {
            CreateFileW(
                name.as_ptr(),
                CLIENT_ACCESS,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                std::ptr::null_mut(),
            )
        };
        if h != INVALID_HANDLE_VALUE {
            let pipe = Pipe(h);
            let mut server = 0u32;
            // SAFETY: our pipe handle.
            let ok = unsafe { GetNamedPipeServerProcessId(pipe.0, &mut server) } != 0;
            if !ok {
                // SAFETY: no arguments.
                let e = unsafe { GetLastError() };
                return Err(format!(
                    "could not ask who serves the pipe ({})",
                    os_error(e)
                ));
            }
            if server != pid {
                return Err(format!(
                    "the pipe is served by process {server}, not by the reader service (process {pid})"
                ));
            }
            return Ok(pipe);
        }
        // SAFETY: no arguments.
        let err = unsafe { GetLastError() };
        if err != ERROR_PIPE_BUSY {
            return Err(format!(
                "could not connect to {PIPE_NAME} ({})",
                os_error(err)
            ));
        }
        // SAFETY: a valid wide string.
        unsafe { WaitNamedPipeW(name.as_ptr(), 2000) };
    }
    Err("the service is busy".into())
}

/// Asks the service about one partition: its raw answer line (as far as
/// any came) and the answer read from it.
fn ask(pid: u32, req: ReadRequest) -> (String, Result<ReadAnswer, String>) {
    let mut raw = Vec::new();
    let answer = ask_raw(pid, req, &mut raw);
    (String::from_utf8_lossy(&raw).trim_end().to_string(), answer)
}

fn ask_raw(pid: u32, req: ReadRequest, answer: &mut Vec<u8>) -> Result<ReadAnswer, String> {
    let pipe = connect(pid)?;
    let line = req.line();
    let mut n = 0u32;
    // SAFETY: our pipe handle and the request bytes.
    let ok = unsafe {
        WriteFile(
            pipe.0,
            line.as_ptr(),
            line.len() as u32,
            &mut n,
            std::ptr::null_mut(),
        )
    } != 0;
    if !ok || n as usize != line.len() {
        // SAFETY: no arguments.
        let e = unsafe { GetLastError() };
        return Err(format!("could not send the request ({})", os_error(e)));
    }
    let mut chunk = [0u8; 512];
    while !answer.contains(&b'\n') && answer.len() <= MAX_ANSWER_BYTES {
        let mut got = 0u32;
        // SAFETY: our pipe handle and a 512-byte buffer.
        let ok = unsafe {
            ReadFile(
                pipe.0,
                chunk.as_mut_ptr(),
                chunk.len() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        } != 0;
        if !ok || got == 0 {
            break;
        }
        answer.extend_from_slice(&chunk[..got as usize]);
    }
    let line = answer
        .split(|&c| c == b'\n')
        .next()
        .filter(|l| !l.is_empty() && l.len() <= MAX_ANSWER_BYTES)
        .ok_or("no answer (the service closed the connection)")?;
    serde_json::from_slice(line).map_err(|e| format!("unreadable answer: {e}"))
}

/// The partitions of `inv` only the device can identify (on disk `only`
/// when given): `(disk index, partition index, disk number, start)`.
fn wanted(inv: &Inventory, only: Option<&str>) -> Vec<(usize, usize, u32, u64)> {
    let mut out = Vec::new();
    for (di, d) in inv.disks.iter().enumerate() {
        if only.is_some_and(|id| id != d.id) {
            continue;
        }
        let Some(n) =
            d.id.strip_prefix("PhysicalDrive")
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|n| d.device_node == format!(r"\\.\PhysicalDrive{n}"))
        else {
            continue;
        };
        for (pi, p) in d.partitions.iter().enumerate() {
            if needs_reading(p) {
                if let Some(start) = p.offset {
                    out.push((di, pi, n, start));
                }
            }
        }
    }
    out
}

/// Fills in every partition of `inv` (of disk `only`, when given) that
/// only the device can identify, from the service. `Err`: the service
/// could not be asked (nothing changed); `Ok(n)`: `n` partitions
/// identified.
pub fn enrich(inv: &mut Inventory, only: Option<&str>) -> Result<usize, Unavailable> {
    let targets = wanted(inv, only);
    if targets.is_empty() {
        return Ok(0);
    }
    log(&format!(
        "scan: {} partition(s) to ask about",
        targets.len()
    ));
    let pid = service_pid()?;
    let mut done = 0;
    let mut last_error = None;
    for (di, pi, disk, start) in targets {
        let p = &mut inv.disks[di].partitions[pi];
        let size = p.size;
        let (raw, result) = ask(pid, ReadRequest { disk, start });
        let outcome = match result {
            Ok(a) => {
                let verdict = describe_verdict(p, &a);
                if apply_answer(p, &a) {
                    done += 1;
                }
                verdict
            }
            Err(e) => {
                let text = format!("failed: {e}");
                last_error = Some(e);
                text
            }
        };
        log(&format!(
            "PhysicalDrive{disk} at {start} ({size} bytes): answer {}; {outcome}",
            if raw.is_empty() { "(none)" } else { &raw }
        ));
    }
    match last_error {
        Some(e) if done == 0 => Err(Unavailable::NoAnswer(e)),
        _ => Ok(done),
    }
}

/// "used: ext4, named “linux”" or "not used: why".
fn describe_verdict(p: &Partition, a: &ReadAnswer) -> String {
    match answer_verdict(p, a) {
        Ok(fs) => match a.label.as_deref().filter(|l| !l.is_empty()) {
            Some(l) => format!("used: {}, named \u{201c}{l}\u{201d}", fs.label()),
            None => format!("used: {}, no name", fs.label()),
        },
        Err(why) => format!("not used: {why}"),
    }
}

/// `fusabit-disks.exe --ask-reader <disk number> [start in bytes]`: asks
/// the reader service, as the app does, about each partition of that disk
/// Windows doesn't lock (or only the one at `start`), and prints for each
/// the request, the service's raw answer and whether the app would use
/// it. Reads only (the service reads 4 KiB of each partition); also
/// logged. Exit 0 when every request got an answer, 1 otherwise, 64 for
/// bad arguments.
pub fn ask_cli(inv: &Inventory, args: &[String]) -> i32 {
    let usage = || {
        eprintln!("usage: fusabit-disks --ask-reader <disk number> [partition start in bytes]");
        64
    };
    let (disk, start) = match args {
        [d] => (d.parse::<u32>().ok(), None),
        [d, s] => match s.parse::<u64>() {
            Ok(s) => (d.parse::<u32>().ok(), Some(s)),
            Err(_) => return usage(),
        },
        _ => return usage(),
    };
    let Some(disk) = disk else { return usage() };
    if let Some(path) = log_path() {
        println!("log: {}", path.display());
    }
    log(&format!("--ask-reader {}", args.join(" ")));
    let pid = match service_pid() {
        Ok(pid) => pid,
        Err(u) => {
            println!("service {SERVICE_NAME}: {}", u.note());
            return 1;
        }
    };
    println!("service {SERVICE_NAME}: running, process {pid}");
    let id = format!("PhysicalDrive{disk}");
    let parts: Vec<&Partition> = inv
        .disks
        .iter()
        .filter(|d| d.id == id)
        .flat_map(|d| d.partitions.iter())
        .collect();
    let mut asks: Vec<(u64, Option<&Partition>)> = match start {
        Some(s) => vec![(s, parts.iter().copied().find(|p| p.offset == Some(s)))],
        None => parts
            .iter()
            .filter(|p| p.locked.is_none() && p.fs != fusabit_core::FsKind::Unallocated)
            .filter_map(|p| p.offset.map(|o| (o, Some(*p))))
            .collect(),
    };
    asks.dedup_by_key(|a| a.0);
    if asks.is_empty() {
        println!("{id}: no unlocked partition to ask about (Windows lists none)");
        return 1;
    }
    let mut failed = false;
    for (start, p) in asks {
        let req = ReadRequest { disk, start };
        let (raw, result) = ask(pid, req);
        let shown = p.map_or("not in Windows' list".to_string(), |p| {
            format!("{} bytes, {} now", p.size, p.fs.label())
        });
        println!("{id} at {start} ({shown})");
        println!("  request: {}", req.line().trim_end());
        println!(
            "  answer:  {}",
            if raw.is_empty() { "(none)" } else { &raw }
        );
        let outcome = match (result, p) {
            (Ok(a), Some(p)) => describe_verdict(p, &a),
            (Ok(_), None) => "not used: no partition of Windows' list starts there".into(),
            (Err(e), _) => {
                failed = true;
                format!("failed: {e}")
            }
        };
        println!("  app:     {outcome}");
        log(&format!(
            "{id} at {start}: answer {}; {outcome}",
            if raw.is_empty() { "(none)" } else { &raw }
        ));
    }
    i32::from(failed)
}
