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

use std::time::{Duration, Instant};

use fusabit_core::identify::needs_reading;
use fusabit_core::reader::{
    apply_answer, ReadAnswer, ReadRequest, MAX_ANSWER_BYTES, PIPE_NAME, SERVICE_NAME,
};
use fusabit_core::Inventory;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_PIPE_BUSY, ERROR_SERVICE_DOES_NOT_EXIST,
    GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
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
        Err(ERROR_ACCESS_DENIED) => open(query).map_err(|_| Unavailable::NotRunning)?,
        Err(ERROR_SERVICE_DOES_NOT_EXIST) => return Err(Unavailable::NotInstalled),
        Err(_) => return Err(Unavailable::NotRunning),
    };
    let st = status(&svc).ok_or(Unavailable::NotRunning)?;
    if st.dwCurrentState == SERVICE_RUNNING && st.dwProcessId != 0 {
        return Ok(st.dwProcessId);
    }
    if disabled(&svc) {
        return Err(Unavailable::Disabled);
    }
    if st.dwCurrentState != SERVICE_START_PENDING {
        // SAFETY: our handle; no arguments for the service.
        if unsafe { StartServiceW(svc.0, 0, std::ptr::null()) } == 0 {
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
    Err(Unavailable::NotRunning)
}

/// Connects to the service's pipe, and only if its server is `pid`.
fn connect(pid: u32) -> Result<Pipe, String> {
    let name = wide(PIPE_NAME);
    for _ in 0..3 {
        // SAFETY: a valid wide string; identification level only, so the
        // server can't act as this user.
        let h = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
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
            if !ok || server != pid {
                return Err("the pipe is not served by the reader service".into());
            }
            return Ok(pipe);
        }
        // SAFETY: no arguments.
        let err = unsafe { GetLastError() };
        if err != ERROR_PIPE_BUSY {
            return Err(format!("could not connect (error {err})"));
        }
        // SAFETY: a valid wide string.
        unsafe { WaitNamedPipeW(name.as_ptr(), 2000) };
    }
    Err("the service is busy".into())
}

/// Asks the service about one partition.
fn ask(pid: u32, req: ReadRequest) -> Result<ReadAnswer, String> {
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
        return Err("could not send the request".into());
    }
    let mut answer = Vec::new();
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
        .ok_or("no answer")?;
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
    let pid = service_pid()?;
    let mut done = 0;
    let mut last_error = None;
    for (di, pi, disk, start) in targets {
        match ask(pid, ReadRequest { disk, start }) {
            Ok(a) => {
                if apply_answer(&mut inv.disks[di].partitions[pi], &a) {
                    done += 1;
                }
            }
            Err(e) => last_error = Some(e),
        }
    }
    match last_error {
        Some(e) if done == 0 => Err(Unavailable::NoAnswer(e)),
        _ => Ok(done),
    }
}
