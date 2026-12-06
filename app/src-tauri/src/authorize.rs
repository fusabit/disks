//! Starting a program as root through macOS Authorization Services.
//!
//! This is the standard authorization prompt of macOS: the same system
//! dialog the "unlock" padlocks in System Settings use. It names the app
//! ("Fusabit Disks wants to make changes"), shows our explanation, and on a
//! Mac with Touch ID it offers Touch ID as well as the password; macOS, not
//! this code, decides that, and it needs no code signing (a signed app only
//! looks more trustworthy in the dialog). The right asked for is
//! `system.privilege.admin`.
//!
//! The tool is started by `AuthorizationExecuteWithPrivileges`. Apple
//! deprecated it (10.7) in favour of launchd daemons, which need a signed app and
//! a developer account (a signed SMAppService daemon), but it is
//! still there. It is looked up at run time, so if a future macOS removes
//! it, [`Started::Unavailable`] is returned and the caller falls back to
//! the `osascript` prompt. Arguments are passed as an argv array, never
//! through a shell.
//!
//! The authorization is kept for [`KEEP`] (macOS's own timeout for this
//! right is 5 minutes), so reading a physical disk's details and then
//! applying a change to it ask only once. Only this process holds it, and
//! it only ever starts our own helper.

use std::ffi::{c_char, c_int, c_void, CString, OsString};
use std::fs::File;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver};

type AuthorizationRef = *mut c_void;
type OSStatus = i32;

#[repr(C)]
struct AuthorizationItem {
    name: *const c_char,
    value_length: usize,
    value: *mut c_void,
    flags: u32,
}

#[repr(C)]
struct AuthorizationItemSet {
    count: u32,
    items: *mut AuthorizationItem,
}

const ERR_AUTHORIZATION_DENIED: OSStatus = -60005;
const ERR_AUTHORIZATION_CANCELED: OSStatus = -60006;
const ERR_INTERACTION_NOT_ALLOWED: OSStatus = -60007;

const FLAG_INTERACTION_ALLOWED: u32 = 1 << 0;
const FLAG_EXTEND_RIGHTS: u32 = 1 << 1;
const FLAG_PRE_AUTHORIZE: u32 = 1 << 4;

#[link(name = "Security", kind = "framework")]
extern "C" {
    fn AuthorizationCreate(
        rights: *const AuthorizationItemSet,
        environment: *const AuthorizationItemSet,
        flags: u32,
        authorization: *mut AuthorizationRef,
    ) -> OSStatus;
    fn AuthorizationCopyRights(
        authorization: AuthorizationRef,
        rights: *const AuthorizationItemSet,
        environment: *const AuthorizationItemSet,
        flags: u32,
        authorized_rights: *mut *mut AuthorizationItemSet,
    ) -> OSStatus;
    fn AuthorizationFreeItemSet(set: *mut AuthorizationItemSet) -> OSStatus;
    fn AuthorizationFree(authorization: AuthorizationRef, flags: u32) -> OSStatus;
}

#[link(name = "System")]
extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn fileno(stream: *mut c_void) -> c_int;
}

/// `RTLD_DEFAULT`: search every loaded image.
const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

type ExecuteWithPrivileges = unsafe extern "C" fn(
    AuthorizationRef,
    *const c_char,
    u32,
    *const *mut c_char,
    *mut *mut c_void,
) -> OSStatus;

/// What happened when asking for administrator rights.
pub enum Started {
    /// The tool is running as root; the receiver gets everything it wrote
    /// to stdout once it has exited.
    Running(Receiver<String>),
    /// The user cancelled the prompt. Nothing ran.
    Cancelled,
    /// macOS did not authorize it (wrong password, not an administrator,
    /// no interaction possible). Nothing ran.
    Denied(String),
    /// Authorization Services can't start the tool on this macOS; use
    /// another way.
    Unavailable(String),
}

/// How long a granted authorization is reused.
const KEEP: std::time::Duration = std::time::Duration::from_secs(270);

/// The last authorization and when it was created.
struct Kept(AuthorizationRef, std::time::Instant);
// SAFETY: an AuthorizationRef is an opaque handle Authorization Services
// lets any thread use; it is only used under the mutex below.
unsafe impl Send for Kept {}

static KEPT: std::sync::Mutex<Option<Kept>> = std::sync::Mutex::new(None);

/// A recent authorization, or `None` (an old one is freed).
fn take_kept() -> Option<AuthorizationRef> {
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    match kept.take() {
        Some(Kept(a, at)) if at.elapsed() < KEEP => {
            *kept = Some(Kept(a, at));
            Some(a)
        }
        Some(Kept(a, _)) => {
            // SAFETY: created by `ask`, no longer used anywhere.
            unsafe { AuthorizationFree(a, 0) };
            None
        }
        None => None,
    }
}

fn keep(auth: AuthorizationRef) {
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if kept.as_ref().is_some_and(|k| k.0 == auth) {
        return;
    }
    if let Some(Kept(old, _)) = kept.take() {
        // SAFETY: replaced; no longer used anywhere.
        unsafe { AuthorizationFree(old, 0) };
    }
    *kept = Some(Kept(auth, std::time::Instant::now()));
}

fn forget(auth: AuthorizationRef) {
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if kept.as_ref().is_some_and(|k| k.0 == auth) {
        *kept = None;
    }
    // SAFETY: created by `ask`; removed from KEPT above.
    unsafe { AuthorizationFree(auth, 0) };
}

/// What [`ask`] got from the prompt.
enum Asked {
    Granted(AuthorizationRef),
    Cancelled,
    Denied(OSStatus),
}

struct Item {
    name: CString,
    value: Vec<u8>,
}

fn raw_items(items: &[Item]) -> Vec<AuthorizationItem> {
    items
        .iter()
        .map(|i| AuthorizationItem {
            name: i.name.as_ptr(),
            value_length: i.value.len(),
            value: if i.value.is_empty() {
                std::ptr::null_mut()
            } else {
                i.value.as_ptr() as *mut c_void
            },
            flags: 0,
        })
        .collect()
}

/// Asks for the right to run a tool as an administrator. With
/// `interaction` false nothing is shown: macOS answers
/// `errAuthorizationInteractionNotAllowed` unless it already holds the right.
fn ask(
    tool: &Path,
    prompt: &str,
    interaction: bool,
    existing: Option<AuthorizationRef>,
) -> Result<Asked, OSStatus> {
    let tool_path = tool.to_string_lossy().into_owned().into_bytes();
    let right = [Item {
        name: CString::new("system.privilege.admin").unwrap(),
        value: tool_path,
    }];
    let env = [Item {
        name: CString::new("prompt").unwrap(),
        value: prompt.as_bytes().to_vec(),
    }];
    let mut right_items = raw_items(&right);
    let mut env_items = raw_items(&env);
    let rights = AuthorizationItemSet {
        count: right_items.len() as u32,
        items: right_items.as_mut_ptr(),
    };
    let environment = AuthorizationItemSet {
        count: env_items.len() as u32,
        items: env_items.as_mut_ptr(),
    };
    let mut auth: AuthorizationRef = existing.unwrap_or(std::ptr::null_mut());
    // SAFETY: the item sets point into vectors that live until the end of
    // this function; `auth` is a reference we created (now or before) and
    // free when it is refused.
    unsafe {
        if existing.is_none() {
            let status = AuthorizationCreate(std::ptr::null(), std::ptr::null(), 0, &mut auth);
            if status != 0 {
                return Err(status);
            }
        }
        let mut flags = FLAG_EXTEND_RIGHTS | FLAG_PRE_AUTHORIZE;
        if interaction {
            flags |= FLAG_INTERACTION_ALLOWED;
        }
        let mut granted: *mut AuthorizationItemSet = std::ptr::null_mut();
        let status = AuthorizationCopyRights(auth, &rights, &environment, flags, &mut granted);
        if !granted.is_null() {
            AuthorizationFreeItemSet(granted);
        }
        match status {
            0 => Ok(Asked::Granted(auth)),
            ERR_AUTHORIZATION_CANCELED => {
                forget(auth);
                Ok(Asked::Cancelled)
            }
            ERR_AUTHORIZATION_DENIED | ERR_INTERACTION_NOT_ALLOWED => {
                forget(auth);
                Ok(Asked::Denied(status))
            }
            other => {
                forget(auth);
                Err(other)
            }
        }
    }
}

/// Shows the authorization prompt (Touch ID or password) and, if the user
/// authorizes, starts `tool` with `args` as root.
pub fn run_as_admin(tool: &Path, args: &[OsString], prompt: &str) -> Started {
    // SAFETY: plain symbol lookup.
    let aewp = unsafe { dlsym(RTLD_DEFAULT, c"AuthorizationExecuteWithPrivileges".as_ptr()) };
    if aewp.is_null() {
        return Started::Unavailable("AuthorizationExecuteWithPrivileges is missing".into());
    }
    // SAFETY: the symbol has this signature (Authorization.h).
    let aewp: ExecuteWithPrivileges = unsafe { std::mem::transmute(aewp) };

    // A recent authorization is used again: macOS shows no prompt while it
    // is still valid.
    let auth = match ask(tool, prompt, true, take_kept()) {
        Ok(Asked::Granted(a)) => a,
        Ok(Asked::Cancelled) => return Started::Cancelled,
        Ok(Asked::Denied(s)) => {
            return Started::Denied(format!("macOS did not authorize the change (status {s})"))
        }
        Err(s) => {
            return Started::Unavailable(format!("Authorization Services failed (status {s})"))
        }
    };

    keep(auth);
    let Ok(tool_c) = CString::new(tool.to_string_lossy().into_owned()) else {
        return Started::Unavailable("the tool path has a NUL byte".into());
    };
    let args_c: Vec<CString> = args
        .iter()
        .filter_map(|a| CString::new(a.to_string_lossy().into_owned()).ok())
        .collect();
    if args_c.len() != args.len() {
        return Started::Unavailable("an argument has a NUL byte".into());
    }
    let mut argv: Vec<*mut c_char> = args_c.iter().map(|a| a.as_ptr() as *mut c_char).collect();
    argv.push(std::ptr::null_mut());

    let mut pipe: *mut c_void = std::ptr::null_mut();
    // SAFETY: `argv` is NULL-terminated and outlives the call; the tool's
    // stdin/stdout come back as a FILE* in `pipe`.
    let status = unsafe { aewp(auth, tool_c.as_ptr(), 0, argv.as_ptr(), &mut pipe) };
    if status != 0 {
        forget(auth);
        return Started::Unavailable(format!(
            "AuthorizationExecuteWithPrivileges failed (status {status})"
        ));
    }
    // The tool's stdout is this pipe; it closes when the tool exits.
    let (tx, rx) = channel();
    // SAFETY: `pipe` is a valid FILE* when the call succeeded. The duplicate
    // keeps the descriptor open for the thread below.
    let fd = if pipe.is_null() {
        -1
    } else {
        unsafe { fileno(pipe) }
    };
    if fd < 0 {
        // No pipe to wait on: the caller sees the end in the events file.
        std::mem::forget(tx);
        return Started::Running(rx);
    }
    std::thread::spawn(move || {
        // SAFETY: the FILE* is never closed or used elsewhere; its
        // descriptor is read until the tool exits, and never closed here
        // (ManuallyDrop).
        let mut f = std::mem::ManuallyDrop::new(unsafe { File::from_raw_fd(fd) });
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = f.read(&mut buf) {
            if out.len() < 64 * 1024 {
                out.extend_from_slice(&buf[..n]);
            }
        }
        let _ = tx.send(String::from_utf8_lossy(&out).into_owned());
    });
    Started::Running(rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Without interaction macOS must answer "not allowed" (nothing is
    /// shown), which proves the structures are laid out the way the
    /// framework reads them. Never shows a prompt.
    #[test]
    fn rights_request_is_understood_by_authorization_services() {
        match ask(Path::new("/usr/bin/true"), "test", false, None) {
            Ok(Asked::Denied(s)) => assert_eq!(s, ERR_INTERACTION_NOT_ALLOWED),
            // Only if this session already holds the right.
            Ok(Asked::Granted(a)) => forget(a),
            Ok(Asked::Cancelled) => panic!("nothing was shown, so nothing can be cancelled"),
            Err(s) => panic!("Authorization Services rejected the request: {s}"),
        }
    }

    #[test]
    fn structures_have_the_sizes_of_the_c_headers() {
        // sizeof(AuthorizationItem) == 32 and sizeof(AuthorizationItemSet)
        // == 16 on arm64 and x86_64 (checked with the SDK's headers).
        assert_eq!(std::mem::size_of::<AuthorizationItem>(), 32);
        assert_eq!(std::mem::size_of::<AuthorizationItemSet>(), 16);
    }
}
