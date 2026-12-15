//! Explorer policies the helper sets for a moment and takes away again:
//! bits in `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\
//! Explorer` (`NoDrives`: drive letters Explorer does not show;
//! `NoDriveAutoRun`: letters with no AutoPlay; `NoDriveTypeAutoRun`: drive
//! types with no AutoPlay).
//!
//! Only the bits this run added are ever taken away again ([`Bits`] names
//! them), so a policy an administrator set stays as it was, also when it
//! changed meanwhile. A value that was not there before is removed again
//! when nothing else is left in it. Explorer is told after every change
//! (`WM_SETTINGCHANGE` "Policy"). The caller records the [`Bits`] before
//! applying them, so a crash can be undone by the next run.

use serde::{Deserialize, Serialize};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
};

const KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\Explorer";

/// Drive letters Explorer does not show (A = bit 0).
pub const NO_DRIVES: &str = "NoDrives";
/// Drive letters without AutoPlay (A = bit 0).
pub const NO_DRIVE_AUTORUN: &str = "NoDriveAutoRun";
/// Drive types without AutoPlay (`DRIVE_REMOVABLE` = bit 2).
pub const NO_DRIVE_TYPE_AUTORUN: &str = "NoDriveTypeAutoRun";
/// `1 << DRIVE_REMOVABLE`.
pub const REMOVABLE_TYPE: u32 = 1 << 2;
/// What Windows does when `NoDriveTypeAutoRun` is not set (0x91: unknown,
/// network and type-0x80 drives without AutoPlay).
pub const TYPE_AUTORUN_DEFAULT: u32 = 0x91;

/// Bits one run added to one policy value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Bits {
    pub name: String,
    /// The bits this run set (those already set are not ours).
    pub added: u32,
    /// The value existed before.
    pub existed: bool,
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: a key we opened.
        unsafe { RegCloseKey(self.0) };
    }
}

fn open() -> std::io::Result<Key> {
    let k = wide(KEY);
    let mut h: HKEY = std::ptr::null_mut();
    // SAFETY: valid strings and out pointer; no class, no security
    // attributes.
    let r = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            k.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_READ | KEY_WRITE,
            std::ptr::null(),
            &mut h,
            std::ptr::null_mut(),
        )
    };
    if r != 0 {
        return Err(std::io::Error::from_raw_os_error(r as i32));
    }
    Ok(Key(h))
}

/// The value now (`None`: not there, or not a DWORD).
fn read(name: &str) -> std::io::Result<Option<u32>> {
    let key = open()?;
    let n = wide(name);
    let mut ty = 0u32;
    let mut v = 0u32;
    let mut len = 4u32;
    // SAFETY: our key, name and 4-byte buffer.
    let r = unsafe {
        RegQueryValueExW(
            key.0,
            n.as_ptr(),
            std::ptr::null(),
            &mut ty,
            &mut v as *mut u32 as *mut u8,
            &mut len,
        )
    };
    Ok((r == 0 && ty == REG_DWORD && len == 4).then_some(v))
}

fn write(name: &str, value: Option<u32>) -> std::io::Result<()> {
    let key = open()?;
    let n = wide(name);
    // SAFETY: our key and name; a 4-byte DWORD.
    let r = unsafe {
        match value {
            Some(v) => RegSetValueExW(
                key.0,
                n.as_ptr(),
                0,
                REG_DWORD,
                &v as *const u32 as *const u8,
                4,
            ),
            None => RegDeleteValueW(key.0, n.as_ptr()),
        }
    };
    if r != 0 {
        return Err(std::io::Error::from_raw_os_error(r as i32));
    }
    Ok(())
}

/// Tells Explorer the policies changed (it reads them again).
fn notify() {
    let what = wide("Policy");
    let mut result = 0usize;
    // SAFETY: a broadcast with a valid string; at most 2 s per window.
    unsafe {
        SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            0,
            what.as_ptr() as isize,
            SMTO_ABORTIFHUNG,
            2000,
            &mut result,
        )
    };
}

/// What setting `bits` in `name` would add (nothing is changed yet).
/// `absent` is what Windows does while the value is not there.
pub fn plan(name: &str, bits: u32, absent: u32) -> std::io::Result<Bits> {
    let now = read(name)?;
    Ok(planned(name, now, bits, absent))
}

fn planned(name: &str, now: Option<u32>, bits: u32, absent: u32) -> Bits {
    Bits {
        name: name.into(),
        added: bits & !now.unwrap_or(absent),
        existed: now.is_some(),
    }
}

/// The value with the planned bits set (`absent`: as in [`plan`]).
fn with_bits(now: Option<u32>, b: &Bits, absent: u32) -> u32 {
    now.unwrap_or(absent) | b.added
}

/// The value once the bits this run added are taken away again: `None`
/// removes a value that was not there before and holds nothing else.
fn without_bits(now: Option<u32>, b: &Bits, absent: u32) -> Option<Option<u32>> {
    let now = now?;
    let left = now & !b.added;
    Some(if !b.existed && left == absent {
        None
    } else {
        Some(left)
    })
}

/// Sets the planned bits.
pub fn apply(b: &Bits, absent: u32) -> std::io::Result<()> {
    if b.added == 0 {
        return Ok(());
    }
    write(&b.name, Some(with_bits(read(&b.name)?, b, absent)))?;
    notify();
    Ok(())
}

/// Takes the bits this run added away again.
pub fn undo(b: &Bits, absent: u32) -> std::io::Result<()> {
    if b.added == 0 {
        return Ok(());
    }
    if let Some(v) = without_bits(read(&b.name)?, b, absent) {
        write(&b.name, v)?;
        notify();
    }
    Ok(())
}

/// What Windows does while `name` is not set.
pub fn absent_value(name: &str) -> u32 {
    if name == NO_DRIVE_TYPE_AUTORUN {
        TYPE_AUTORUN_DEFAULT
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_bits_this_run_added_are_taken_away() {
        // Z (bit 25) hidden; the administrator had hidden A already.
        let b = planned(NO_DRIVES, Some(1), 1 << 25, 0);
        assert_eq!((b.added, b.existed), (1 << 25, true));
        assert_eq!(with_bits(Some(1), &b, 0), 1 | 1 << 25);
        // Someone hid B meanwhile: kept.
        assert_eq!(
            without_bits(Some(1 | 2 | 1 << 25), &b, 0),
            Some(Some(1 | 2))
        );
        // A bit that was set already is not ours.
        let b = planned(NO_DRIVES, Some(1 << 25), 1 << 25, 0);
        assert_eq!(b.added, 0);
    }

    #[test]
    fn a_value_that_was_not_there_goes_away_again() {
        let b = planned(NO_DRIVE_AUTORUN, None, 1 << 25, 0);
        assert_eq!(with_bits(None, &b, 0), 1 << 25);
        assert_eq!(without_bits(Some(1 << 25), &b, 0), Some(None));
        // Someone else set it meanwhile: only our bit goes.
        assert_eq!(without_bits(Some(1 << 25 | 4), &b, 0), Some(Some(4)));
        // Removed meanwhile: nothing to do.
        assert_eq!(without_bits(None, &b, 0), None);
    }

    /// NoDriveTypeAutoRun missing means 0x91: setting the removable bit
    /// must not turn AutoPlay on for the types 0x91 keeps off.
    #[test]
    fn a_missing_drive_type_policy_keeps_windows_default() {
        let absent = absent_value(NO_DRIVE_TYPE_AUTORUN);
        let b = planned(NO_DRIVE_TYPE_AUTORUN, None, REMOVABLE_TYPE, absent);
        assert_eq!(with_bits(None, &b, absent), 0x95);
        assert_eq!(without_bits(Some(0x95), &b, absent), Some(None));
        // 0x91 already set by an administrator: kept as a value.
        let b = planned(NO_DRIVE_TYPE_AUTORUN, Some(0x91), REMOVABLE_TYPE, absent);
        assert_eq!(without_bits(Some(0x95), &b, absent), Some(Some(0x91)));
    }
}
