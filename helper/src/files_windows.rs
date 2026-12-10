//! Strict checks on the two files the helper is given, on Windows. It runs
//! elevated (UAC), so it must not be tricked into reading or writing
//! somewhere else:
//! - both files are in one private folder: a real folder (no junction or
//!   other reparse point) whose access list grants access only to its
//!   owner, SYSTEM and Administrators (the app creates it so, under
//!   `%LOCALAPPDATA%\Fusabit Disks\requests\`);
//! - the folder is held open without delete sharing for the whole run,
//!   so it can't be renamed or replaced, and every file opened is checked
//!   to be in exactly that folder (its final path, after the open);
//! - the request is a regular file, not a reparse point, owned by the
//!   folder's owner, at most `MAX_REQUEST_BYTES`;
//! - the events file is new (never an existing file or a reparse point);
//!   it takes the folder's access list, so the app can read it.

use std::ffi::c_void;
use std::fs::File;
use std::io::Read;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows_sys::Win32::Foundation::{LocalFree, HANDLE};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSidToSidW, GetSecurityInfo, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    EqualSid, GetAce, ACE_HEADER, ACL, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetFileInformationByHandle, GetFinalPathNameByHandleW, BY_HANDLE_FILE_INFORMATION,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT,
};

use crate::protocol::{Request, MAX_REQUEST_BYTES};

const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_WRITE: u32 = 2;

/// The private folder, held open (no delete sharing) for the whole run.
#[derive(Debug)]
pub struct WorkDir {
    pub path: PathBuf,
    /// The folder's final path, as Windows resolves the open handle.
    real: String,
    owner: Sid,
    _dir: File,
}

/// A SID from `GetSecurityInfo` or `ConvertStringSidToSidW`, with the
/// memory that holds it (freed with `LocalFree`).
#[derive(Debug)]
struct Sid {
    sid: PSID,
    mem: *mut c_void,
}

impl Drop for Sid {
    fn drop(&mut self) {
        // SAFETY: allocated by the system call that returned it.
        unsafe { LocalFree(self.mem) };
    }
}

impl Sid {
    fn well_known(s: &str) -> Option<Sid> {
        let w: Vec<u16> = s.encode_utf16().chain([0]).collect();
        let mut sid: PSID = std::ptr::null_mut();
        // SAFETY: a valid wide string; the SID is allocated for us.
        (unsafe { ConvertStringSidToSidW(w.as_ptr(), &mut sid) } != 0)
            .then_some(Sid { sid, mem: sid })
    }

    fn is(&self, other: PSID) -> bool {
        // SAFETY: both are valid SIDs.
        unsafe { EqualSid(self.sid, other) != 0 }
    }
}

/// Owner and access list of an open file or folder.
struct Security {
    owner: PSID,
    dacl: *mut ACL,
    sd: PSECURITY_DESCRIPTOR,
}

impl Drop for Security {
    fn drop(&mut self) {
        // SAFETY: the descriptor GetSecurityInfo allocated.
        unsafe { LocalFree(self.sd) };
    }
}

fn security(f: &File) -> Result<Security, String> {
    let mut owner: PSID = std::ptr::null_mut();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: an open handle; the outputs point into `sd`, which we free.
    let r = unsafe {
        GetSecurityInfo(
            f.as_raw_handle() as HANDLE,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        )
    };
    if r != 0 {
        return Err(format!("could not read its permissions (error {r})"));
    }
    Ok(Security { owner, dacl, sd })
}

/// The owner as a SID we keep (copied by taking the descriptor along).
fn owner_of(f: &File) -> Result<(Security, PSID), String> {
    let s = security(f)?;
    let o = s.owner;
    Ok((s, o))
}

fn attributes(f: &File) -> Result<u32, String> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: an open handle and our own buffer.
    if unsafe { GetFileInformationByHandle(f.as_raw_handle() as HANDLE, &mut info) } == 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    Ok(info.dwFileAttributes)
}

/// Where Windows says the open handle `f` really is.
fn final_path(f: &File) -> Result<String, String> {
    let mut buf = vec![0u16; 1024];
    // SAFETY: our buffer, its length passed.
    let n = unsafe {
        GetFinalPathNameByHandleW(
            f.as_raw_handle() as HANDLE,
            buf.as_mut_ptr(),
            buf.len() as u32,
            0,
        )
    } as usize;
    if n == 0 || n >= buf.len() {
        return Err("could not tell where it is".into());
    }
    Ok(String::from_utf16_lossy(&buf[..n]))
}

/// The plain file name of `path` (no folder part, not `.` or `..`).
fn name_of(path: &Path) -> Result<&Path, String> {
    path.file_name()
        .map(Path::new)
        .ok_or_else(|| "bad file name".to_string())
}

fn wide_len(p: &Path) -> usize {
    p.as_os_str().encode_wide().count()
}

/// The private folder both files must be in.
pub fn work_dir(request: &Path, events: &Path) -> Result<WorkDir, String> {
    let dir = request
        .parent()
        .filter(|d| d.is_absolute())
        .ok_or("the request path must be absolute")?;
    if events.parent() != Some(dir) {
        return Err("the request and events files must be in the same folder".into());
    }
    name_of(events)?;
    name_of(request)?;
    if wide_len(dir) > 900 {
        return Err("the folder path is too long".into());
    }
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?;
    let attrs = attributes(&handle).map_err(|e| format!("{}: {e}", dir.display()))?;
    if attrs & FILE_ATTRIBUTE_DIRECTORY == 0 {
        return Err(format!("{} is not a folder", dir.display()));
    }
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(format!(
            "{} must be a real folder, not a link or junction",
            dir.display()
        ));
    }
    let sec = security(&handle).map_err(|e| format!("{}: {e}", dir.display()))?;
    private(&sec).map_err(|e| format!("{} must be private: {e}", dir.display()))?;
    // Keep the owner: the request must be theirs.
    let owner = copy_sid(sec.owner)?;
    let real = final_path(&handle)?;
    Ok(WorkDir {
        path: dir.to_path_buf(),
        real,
        owner,
        _dir: handle,
    })
}

/// A copy of `sid` we own (through its string form).
fn copy_sid(sid: PSID) -> Result<Sid, String> {
    use windows_sys::Win32::Security::Authorization::ConvertSidToStringSidW;
    let mut s: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: a valid SID; the string is allocated for us and freed below.
    if unsafe { ConvertSidToStringSidW(sid, &mut s) } == 0 {
        return Err("could not read the folder's owner".into());
    }
    // SAFETY: a NUL-terminated wide string from the call above.
    let text = unsafe {
        let mut n = 0;
        while *s.add(n) != 0 {
            n += 1;
        }
        let t = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        LocalFree(s as *mut c_void);
        t
    };
    Sid::well_known(&text).ok_or_else(|| "could not read the folder's owner".into())
}

/// Every entry of the access list that grants anything names the owner,
/// SYSTEM or Administrators; a folder without an access list (everyone
/// may do anything) is refused.
fn private(sec: &Security) -> Result<(), String> {
    if sec.dacl.is_null() {
        return Err("it has no access list".into());
    }
    let system = Sid::well_known("S-1-5-18").ok_or("no SYSTEM SID")?;
    let admins = Sid::well_known("S-1-5-32-544").ok_or("no Administrators SID")?;
    // SAFETY: a valid ACL from GetSecurityInfo.
    let count = unsafe { (*sec.dacl).AceCount };
    for i in 0..count as u32 {
        let mut ace: *mut c_void = std::ptr::null_mut();
        // SAFETY: index within AceCount; the ACE points into the ACL.
        if unsafe { GetAce(sec.dacl, i, &mut ace) } == 0 {
            return Err("its access list could not be read".into());
        }
        // SAFETY: every ACE starts with an ACE_HEADER.
        let header = unsafe { &*(ace as *const ACE_HEADER) };
        if header.AceType != ACCESS_ALLOWED_ACE_TYPE {
            // Deny entries only take rights away; any other kind of
            // allow entry is not expected here.
            if matches!(header.AceType, 1 | 6) {
                continue;
            }
            return Err(format!("unexpected access entry (type {})", header.AceType));
        }
        // ACCESS_ALLOWED_ACE: header (4 bytes), mask (4 bytes), then the SID.
        // SAFETY: the SID follows the mask inside this ACE.
        let sid = unsafe { (ace as *mut u8).add(8) } as PSID;
        // SAFETY: both are valid SIDs.
        let owner = unsafe { EqualSid(sec.owner, sid) != 0 };
        if !(owner || system.is(sid) || admins.is(sid)) {
            return Err("someone else has access to it".into());
        }
    }
    Ok(())
}

impl WorkDir {
    /// `name` in this folder, checked to be exactly there once open.
    fn open_in(&self, name: &Path, create: bool) -> Result<File, String> {
        let path = self.path.join(name);
        let mut o = std::fs::OpenOptions::new();
        o.share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        if create {
            o.write(true).create_new(true);
        } else {
            o.read(true);
        }
        let f = o
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let attrs = attributes(&f)?;
        if attrs & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY) != 0 {
            return Err(format!("{} is not a regular file", path.display()));
        }
        let real = final_path(&f)?;
        let expected = format!(r"{}\{}", self.real, name.display());
        if !real.eq_ignore_ascii_case(&expected) {
            return Err(format!("{} is not in the private folder", path.display()));
        }
        Ok(f)
    }
}

/// Reads and parses the request file with the checks above.
pub fn read_request(dir: &WorkDir, path: &Path) -> Result<Request, String> {
    let shown = path.display();
    let f = dir.open_in(name_of(path)?, false)?;
    let (_sec, owner) = owner_of(&f)?;
    if !dir.owner.is(owner) {
        return Err(format!(
            "{shown} does not belong to the owner of its folder"
        ));
    }
    let len = f.metadata().map_err(|e| e.to_string())?.len();
    if len > MAX_REQUEST_BYTES {
        return Err(format!("{shown} is too large"));
    }
    let mut text = String::new();
    f.take(MAX_REQUEST_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("read {shown}: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("the request is not valid: {e}"))
}

/// Creates the events file (new only, no reparse points), with the
/// folder's access list.
pub fn create_events(dir: &WorkDir, path: &Path) -> Result<File, String> {
    dir.open_in(name_of(path)?, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQ: &str = r#"{"version":1,"disks":["PhysicalDrive4"],"operations":[]}"#;

    fn folder(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("fusabit-files-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn a_folder_others_can_reach_is_refused() {
        // %TEMP% folders inherit the user's profile permissions, which
        // grant only the user, SYSTEM and Administrators: accepted. A
        // folder under the shared temp folder would not be.
        let d = folder("ok");
        let (r, e) = (d.join("request.json"), d.join("events.jsonl"));
        std::fs::write(&r, REQ).unwrap();
        let w = work_dir(&r, &e).unwrap();
        assert_eq!(read_request(&w, &r).unwrap().disks, ["PhysicalDrive4"]);
        create_events(&w, &e).unwrap();
        assert!(
            create_events(&w, &e).is_err(),
            "the events file must be new"
        );
        drop(w);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn paths_must_be_absolute_and_together() {
        assert!(work_dir(Path::new("request.json"), Path::new("events.jsonl")).is_err());
        let d = folder("apart");
        let other = folder("apart2");
        assert!(work_dir(&d.join("r.json"), &other.join("e.jsonl")).is_err());
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&other);
    }

    #[test]
    fn a_public_folder_is_refused() {
        // C:\Users\Public grants everyone access.
        let public = std::env::var_os("PUBLIC").map(PathBuf::from);
        if let Some(p) = public.filter(|p| p.is_dir()) {
            let err = work_dir(&p.join("r.json"), &p.join("e.jsonl")).unwrap_err();
            assert!(err.contains("private"), "{err}");
        }
    }
}
