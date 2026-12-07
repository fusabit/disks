//! Tells the app when macOS's disks change: a disk plugged in or removed,
//! a volume mounted, unmounted or ejected (also from Finder), a volume
//! renamed. Read-only: it only listens to DiskArbitration's notifications
//! (appeared, disappeared, description changed) on a thread of its own
//! with its own run loop, and calls back; it never approves, declines or
//! changes anything.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

type CFAllocatorRef = *const c_void;
type CFArrayRef = *const c_void;
type CFRunLoopRef = *mut c_void;
type CFStringRef = *const c_void;
type DASessionRef = *mut c_void;
type DADiskRef = *mut c_void;

type DiskCallback = extern "C" fn(disk: DADiskRef, context: *mut c_void);
type ChangedCallback = extern "C" fn(disk: DADiskRef, keys: CFArrayRef, context: *mut c_void);

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFRunLoopDefaultMode: CFStringRef;
    fn CFRunLoopGetCurrent() -> CFRunLoopRef;
    fn CFRunLoopRun();
}

#[link(name = "DiskArbitration", kind = "framework")]
extern "C" {
    fn DASessionCreate(allocator: CFAllocatorRef) -> DASessionRef;
    fn DASessionScheduleWithRunLoop(session: DASessionRef, rl: CFRunLoopRef, mode: CFStringRef);
    fn DARegisterDiskAppearedCallback(
        session: DASessionRef,
        match_: *const c_void,
        callback: DiskCallback,
        context: *mut c_void,
    );
    fn DARegisterDiskDisappearedCallback(
        session: DASessionRef,
        match_: *const c_void,
        callback: DiskCallback,
        context: *mut c_void,
    );
    fn DARegisterDiskDescriptionChangedCallback(
        session: DASessionRef,
        match_: *const c_void,
        watch: CFArrayRef,
        callback: ChangedCallback,
        context: *mut c_void,
    );
}

struct Watcher {
    /// DiskArbitration first reports every disk that is already there;
    /// those are not changes.
    ready: AtomicBool,
    on_change: Box<dyn Fn() + Send + Sync>,
}

impl Watcher {
    fn fire(&self) {
        if self.ready.load(Ordering::SeqCst) {
            (self.on_change)();
        }
    }
}

extern "C" fn disk_event(_disk: DADiskRef, context: *mut c_void) {
    // SAFETY: `context` is the leaked `Watcher`, alive for the process.
    unsafe { &*(context as *const Watcher) }.fire();
}

extern "C" fn changed_event(_disk: DADiskRef, _keys: CFArrayRef, context: *mut c_void) {
    // SAFETY: as above.
    unsafe { &*(context as *const Watcher) }.fire();
}

/// Calls `on_change` (on the watcher's thread) after every disk change,
/// for the rest of the process. Callers debounce: one plug-in gives
/// several events.
pub fn watch(on_change: impl Fn() + Send + Sync + 'static) -> Result<(), String> {
    let watcher: &'static Watcher = Box::leak(Box::new(Watcher {
        ready: AtomicBool::new(false),
        on_change: Box::new(on_change),
    }));
    let context = watcher as *const Watcher as usize;
    std::thread::Builder::new()
        .name("disk-events".into())
        .spawn(move || {
            let context = context as *mut c_void;
            // SAFETY: DiskArbitration on this thread's own run loop; the
            // context lives for the whole process.
            unsafe {
                let session = DASessionCreate(std::ptr::null());
                if session.is_null() {
                    return;
                }
                DARegisterDiskAppearedCallback(session, std::ptr::null(), disk_event, context);
                DARegisterDiskDisappearedCallback(session, std::ptr::null(), disk_event, context);
                DARegisterDiskDescriptionChangedCallback(
                    session,
                    std::ptr::null(),
                    std::ptr::null(),
                    changed_event,
                    context,
                );
                DASessionScheduleWithRunLoop(session, CFRunLoopGetCurrent(), kCFRunLoopDefaultMode);
                CFRunLoopRun();
            }
        })
        .map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(2));
        watcher.ready.store(true, Ordering::SeqCst);
    });
    Ok(())
}
