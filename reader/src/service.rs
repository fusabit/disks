//! The service: the control dispatcher, and one named-pipe instance that
//! serves one client at a time, one request per connection.

use std::ffi::c_void;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::time::{Duration, Instant};

use fusabit_core::reader::{
    CLIENT_TIMEOUT_MS, MAX_REQUEST_BYTES, PIPE_NAME, PIPE_SDDL, SERVICE_NAME,
};
use windows_sys::core::PWSTR;
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_CALL_NOT_IMPLEMENTED, ERROR_PIPE_CONNECTED,
    GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE, NO_ERROR,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PeekNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOPPED,
    SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};

static STATUS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static STOP: AtomicBool = AtomicBool::new(false);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Runs under the service control manager; started any other way it
/// only says so.
pub fn run() -> ExitCode {
    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: std::ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: a null-terminated table whose strings outlive the call
    // (it returns when the service has stopped).
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        eprintln!(
            "fusabit-reader runs only as the Windows service {SERVICE_NAME}, which the Fusabit Disks installer sets up."
        );
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

fn set_status(state: SERVICE_STATUS_CURRENT_STATE, exit: u32) {
    let h = STATUS.load(Ordering::SeqCst) as SERVICE_STATUS_HANDLE;
    if h.is_null() {
        return;
    }
    let accepted = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: accepted,
        dwWin32ExitCode: exit,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: if state == SERVICE_RUNNING || state == SERVICE_STOPPED {
            0
        } else {
            3000
        },
    };
    // SAFETY: our own status handle and a filled-in status.
    unsafe { SetServiceStatus(h, &status) };
}

unsafe extern "system" fn handler(
    control: u32,
    _event: u32,
    _data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            STOP.store(true, Ordering::SeqCst);
            set_status(SERVICE_STOP_PENDING, NO_ERROR);
            wake();
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => NO_ERROR,
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

/// Connects to our own pipe once, so a waiting `ConnectNamedPipe`
/// returns and the loop sees `STOP`.
fn wake() {
    let name = wide(PIPE_NAME);
    // SAFETY: a valid wide string; the handle is closed at once.
    unsafe {
        let h = CreateFileW(
            name.as_ptr(),
            GENERIC_READ,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        );
        if h != INVALID_HANDLE_VALUE {
            CloseHandle(h);
        }
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let name = wide(SERVICE_NAME);
    // SAFETY: a valid wide string; the handler is a plain function.
    let h = unsafe {
        RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(handler), std::ptr::null_mut())
    };
    if h.is_null() {
        return;
    }
    STATUS.store(h, Ordering::SeqCst);
    set_status(SERVICE_START_PENDING, NO_ERROR);
    let pipe = match create_pipe() {
        Ok(p) => p,
        Err(code) => {
            set_status(SERVICE_STOPPED, code);
            return;
        }
    };
    set_status(SERVICE_RUNNING, NO_ERROR);
    serve(pipe);
    // SAFETY: our own pipe handle.
    unsafe { CloseHandle(pipe) };
    set_status(SERVICE_STOPPED, NO_ERROR);
}

/// The one instance of the pipe, created first (`FILE_FLAG_FIRST_PIPE_
/// INSTANCE`: if anyone else holds the name, the service does not start
/// rather than share it), never closed while the service runs (so the
/// name is never free for another process), local clients only, with
/// [`PIPE_SDDL`]. Returns the Windows error code on failure.
fn create_pipe() -> Result<HANDLE, u32> {
    let sddl = wide(PIPE_SDDL);
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: a valid wide string; `sd` receives a LocalAlloc'd
    // descriptor, freed below.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    } == 0
    {
        // SAFETY: no arguments.
        return Err(unsafe { GetLastError() });
    }
    let sa = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let name = wide(PIPE_NAME);
    // SAFETY: valid arguments; the descriptor lives until after the call.
    let h = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            4096,
            4096,
            0,
            &sa,
        )
    };
    // SAFETY: no arguments.
    let err = unsafe { GetLastError() };
    // SAFETY: allocated by ConvertStringSecurityDescriptor… above.
    unsafe { LocalFree(sd as _) };
    if h == INVALID_HANDLE_VALUE {
        return Err(err);
    }
    Ok(h)
}

/// One client after another until the service is stopped.
fn serve(pipe: HANDLE) {
    while !STOP.load(Ordering::SeqCst) {
        // SAFETY: our pipe handle, synchronous.
        let connected = unsafe { ConnectNamedPipe(pipe, std::ptr::null_mut()) } != 0
            || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
        if STOP.load(Ordering::SeqCst) {
            break;
        }
        if connected {
            serve_one(pipe);
        } else {
            std::thread::sleep(Duration::from_millis(50));
        }
        // SAFETY: our pipe handle; drops the client, keeps the instance.
        unsafe { DisconnectNamedPipe(pipe) };
    }
}

/// Bytes waiting in the pipe, or `None` once the client is gone.
fn waiting(pipe: HANDLE) -> Option<u32> {
    let mut avail = 0u32;
    // SAFETY: our pipe handle; only the count is asked for.
    let ok = unsafe {
        PeekNamedPipe(
            pipe,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            &mut avail,
            std::ptr::null_mut(),
        )
    } != 0;
    ok.then_some(avail)
}

/// Reads one request line (at most [`MAX_REQUEST_BYTES`], within
/// [`CLIENT_TIMEOUT_MS`]), answers it, and waits (as long again at most)
/// for the client to take the answer and hang up. A client that sends
/// nothing, too much or too slowly gets nothing more than a refusal.
fn serve_one(pipe: HANDLE) {
    let deadline = Instant::now() + Duration::from_millis(CLIENT_TIMEOUT_MS);
    let mut buf: Vec<u8> = Vec::with_capacity(MAX_REQUEST_BYTES + 1);
    loop {
        if buf.contains(&b'\n') || buf.len() > MAX_REQUEST_BYTES {
            break;
        }
        let Some(avail) = waiting(pipe) else { return };
        if avail == 0 {
            if Instant::now() > deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
            continue;
        }
        // Never more than one byte past the limit: enough to refuse.
        let room = (MAX_REQUEST_BYTES + 1 - buf.len()).min(avail as usize);
        let mut chunk = vec![0u8; room];
        let mut got = 0u32;
        // SAFETY: our pipe handle; `chunk` has `room` bytes; there are
        // at least that many waiting, so this does not block.
        let ok = unsafe {
            ReadFile(
                pipe,
                chunk.as_mut_ptr(),
                room as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        } != 0;
        if !ok {
            return;
        }
        buf.extend_from_slice(&chunk[..got as usize]);
    }
    let answer = crate::answer_for(&buf, fusabit_disk_io::winprobe::read_partition_head);
    let line = crate::answer_line(&answer);
    let mut written = 0usize;
    while written < line.len() {
        let mut n = 0u32;
        // SAFETY: our pipe handle and a slice of the line. The answer
        // (< 2 KiB) fits the pipe's 4 KiB buffer, so this does not wait
        // for the client.
        let ok = unsafe {
            WriteFile(
                pipe,
                line[written..].as_ptr(),
                (line.len() - written) as u32,
                &mut n,
                std::ptr::null_mut(),
            )
        } != 0;
        if !ok || n == 0 {
            return;
        }
        written += n as usize;
    }
    // Disconnecting discards what the client has not read yet: wait
    // until it hung up (or the time is up).
    let deadline = Instant::now() + Duration::from_millis(CLIENT_TIMEOUT_MS);
    while waiting(pipe).is_some() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
}
