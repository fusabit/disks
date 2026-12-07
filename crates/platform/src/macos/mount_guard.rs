//! Keeps macOS from mounting the partitions of one disk while we work on
//! them.
//!
//! After every change to a partition table macOS reads the table again and
//! mounts what it recognises (NTFS read-only, FAT, HFS+), often within a
//! second. A tool that then opens the partition fails with "Resource busy"
//! (seen with `ntfsresize` and `ntfsfix` on a USB stick). A
//! [`MountGuard`] answers every DiskArbitration mount request for a
//! partition of its disk with "not permitted" until it is dropped (or
//! [`MountGuard::allow`] lets mounts through, e.g. while `diskutil`
//! itself formats a volume and mounts it).
//!
//! It never unmounts or changes anything itself; it only declines mounts.
//! The approval callback runs on a thread of its own with its own run loop.

use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};

type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFRunLoopRef = *mut c_void;
type CFStringRef = *const c_void;
type DASessionRef = *mut c_void;
type DADiskRef = *mut c_void;
type DADissenterRef = *mut c_void;
type DAReturn = i32;

/// `kDAReturnNotPermitted` (DADissenter.h, err_local | err_local_diskarbitration | 0x08).
const DA_RETURN_NOT_PERMITTED: DAReturn = 0xF8DA_0008_u32 as i32;

type ApprovalCallback = extern "C" fn(disk: DADiskRef, context: *mut c_void) -> DADissenterRef;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: CFStringRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopRun();
    fn CFRunLoopStop(rl: CFRunLoopRef);
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
}

#[link(name = "DiskArbitration", kind = "framework")]
extern "C" {
    fn DASessionCreate(allocator: CFAllocatorRef) -> DASessionRef;
    fn DASessionScheduleWithRunLoop(session: DASessionRef, rl: CFRunLoopRef, mode: CFStringRef);
    fn DASessionUnscheduleFromRunLoop(session: DASessionRef, rl: CFRunLoopRef, mode: CFStringRef);
    fn DARegisterDiskMountApprovalCallback(
        session: DASessionRef,
        match_: *const c_void,
        callback: ApprovalCallback,
        context: *mut c_void,
    );
    fn DAUnregisterApprovalCallback(
        session: DASessionRef,
        callback: *const c_void,
        context: *mut c_void,
    );
    fn DADiskGetBSDName(disk: DADiskRef) -> *const c_char;
    fn DADissenterCreate(
        allocator: CFAllocatorRef,
        status: DAReturn,
        string: CFStringRef,
    ) -> DADissenterRef;
}

/// What the callback needs; owned by the guard, borrowed by the callback
/// through the context pointer while the session is scheduled.
struct State {
    disk: String,
    blocking: AtomicBool,
    declined: Mutex<Vec<String>>,
}

/// Whether `bsd` (e.g. `disk6s2`) is a partition of `disk` (`disk6`).
pub fn is_partition_of(bsd: &str, disk: &str) -> bool {
    bsd.strip_prefix(disk)
        .and_then(|r| r.strip_prefix('s'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

extern "C" fn approve_mount(disk: DADiskRef, context: *mut c_void) -> DADissenterRef {
    // SAFETY: `context` is the `State` the guard keeps alive until the
    // callback is unregistered and the run loop has stopped.
    let state = unsafe { &*(context as *const State) };
    // SAFETY: DiskArbitration passes a valid disk; the name may be NULL.
    let name = unsafe { DADiskGetBSDName(disk) };
    if name.is_null() || !state.blocking.load(Ordering::SeqCst) {
        return std::ptr::null_mut();
    }
    // SAFETY: a NUL-terminated C string owned by `disk`.
    let bsd = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    if !is_partition_of(&bsd, &state.disk) {
        return std::ptr::null_mut();
    }
    if let Ok(mut d) = state.declined.lock() {
        d.push(bsd);
    }
    // SAFETY: plain constructor; DiskArbitration releases the dissenter.
    unsafe { DADissenterCreate(std::ptr::null(), DA_RETURN_NOT_PERMITTED, std::ptr::null()) }
}

/// A run loop reference that may be sent to the thread that stops it.
struct RunLoop(CFRunLoopRef);
// SAFETY: CFRunLoopStop may be called from any thread.
unsafe impl Send for RunLoop {}

/// Declines mounts of the partitions of one disk while it lives.
pub struct MountGuard {
    state: Arc<State>,
    run_loop: CFRunLoopRef,
    thread: Option<std::thread::JoinHandle<()>>,
}

// SAFETY: the run loop reference is only used to stop it (thread-safe).
unsafe impl Send for MountGuard {}

impl MountGuard {
    /// Starts declining mounts of `disk`'s partitions (`disk` is a whole
    /// disk identifier such as `disk6`).
    pub fn new(disk: &str) -> Result<MountGuard, String> {
        let state = Arc::new(State {
            disk: disk.to_string(),
            blocking: AtomicBool::new(true),
            declined: Mutex::new(Vec::new()),
        });
        let (tx, rx) = mpsc::channel::<Result<RunLoop, String>>();
        let for_thread = Arc::clone(&state);
        let thread = std::thread::Builder::new()
            .name("mount-guard".into())
            .spawn(move || {
                let context = Arc::as_ptr(&for_thread) as *mut c_void;
                // SAFETY: CoreFoundation/DiskArbitration calls on this
                // thread's own run loop; `for_thread` outlives the session.
                unsafe {
                    let session = DASessionCreate(std::ptr::null());
                    if session.is_null() {
                        let _ = tx.send(Err("DASessionCreate failed".into()));
                        return;
                    }
                    // Retained for the guard: the thread's run loop is freed
                    // when the thread ends, and Drop may still stop it.
                    let rl = CFRunLoopGetCurrent();
                    CFRetain(rl as CFTypeRef);
                    DARegisterDiskMountApprovalCallback(
                        session,
                        std::ptr::null(),
                        approve_mount,
                        context,
                    );
                    DASessionScheduleWithRunLoop(session, rl, kCFRunLoopDefaultMode);
                    let _ = tx.send(Ok(RunLoop(rl)));
                    CFRunLoopRun();
                    DAUnregisterApprovalCallback(session, approve_mount as *const c_void, context);
                    DASessionUnscheduleFromRunLoop(session, rl, kCFRunLoopDefaultMode);
                    CFRelease(session as CFTypeRef);
                }
                drop(for_thread);
            })
            .map_err(|e| e.to_string())?;
        let run_loop = match rx.recv() {
            Ok(Ok(rl)) => rl.0,
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err("the mount guard thread ended".into()),
        };
        Ok(MountGuard {
            state,
            run_loop,
            thread: Some(thread),
        })
    }

    /// Lets mounts through (`true`) or declines them again (`false`).
    pub fn allow(&self, allow: bool) {
        self.state.blocking.store(!allow, Ordering::SeqCst);
    }

    /// Partitions whose mount was declined so far.
    pub fn declined(&self) -> Vec<String> {
        self.state
            .declined
            .lock()
            .map(|d| d.clone())
            .unwrap_or_default()
    }
}

impl Drop for MountGuard {
    fn drop(&mut self) {
        // SAFETY: the run loop belongs to the guard's thread, which is
        // still running it (CFRunLoopRun returns only when stopped). If
        // the stop arrives before the loop runs, it is retried.
        while let Some(t) = &self.thread {
            unsafe { CFRunLoopStop(self.run_loop) };
            if t.is_finished() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        // SAFETY: retained in `new` for exactly this guard.
        unsafe { CFRelease(self.run_loop as CFTypeRef) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_partitions_of_the_disk_are_held() {
        assert!(is_partition_of("disk6s1", "disk6"));
        assert!(is_partition_of("disk6s12", "disk6"));
        assert!(!is_partition_of("disk6", "disk6"));
        assert!(!is_partition_of("disk60s1", "disk6"));
        assert!(!is_partition_of("disk7s1", "disk6"));
        assert!(!is_partition_of("disk6s1s2", "disk6"));
    }

    /// Starts and stops a guard for a disk that does not exist: nothing is
    /// declined, nothing hangs. Touches no disk.
    #[test]
    fn starts_and_stops_cleanly() {
        let g = MountGuard::new("disk999").unwrap();
        g.allow(true);
        g.allow(false);
        assert!(g.declined().is_empty());
        drop(g);
    }

    #[test]
    fn many_guards_stop_without_crashing() {
        // Dropping used to stop a run loop its thread had already freed.
        for _ in 0..300 {
            drop(MountGuard::new("disk999").unwrap());
        }
    }
}
