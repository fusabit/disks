//! Windows: the protocol of the read-only reader service
//! (`fusabit-reader.exe`, service `FusabitDisksReader`), which tells the
//! app, running without administrator rights, which file system an
//! unmounted partition holds (ext2/3/4, HFS+, APFS, … that Windows can't
//! read), from the partition's first few KB.
//!
//! One request per connection to a local named pipe: one line of plain
//! text, `fusabit-reader 1 <disk number> <partition start in bytes>\n`,
//! nothing else accepted ([`parse_request`]). The service checks both
//! against its own fresh read of that disk's partition table and answers
//! with one line of JSON ([`ReadAnswer`]): file system, label, size and
//! space in use, or a refusal. Pure: the service and the app do the I/O.

use serde::{Deserialize, Serialize};

use crate::identify::Found;
use crate::{FsKind, Partition};

/// The service's name (`sc query FusabitDisksReader`).
pub const SERVICE_NAME: &str = "FusabitDisksReader";

/// The pipe the service listens on.
pub const PIPE_NAME: &str = r"\\.\pipe\FusabitDisks.Reader";

/// The pipe's security descriptor: SYSTEM (the service) full access;
/// interactively logged-on users (`IU`) only read data, write data, read
/// attributes, read control and synchronize (0x120083), so no client can
/// create another instance of the pipe (that is `FILE_APPEND_DATA`,
/// which `GENERIC_WRITE` would include); network logons (`NU`) denied
/// first. Protected (`P`): nothing inherited.
pub const PIPE_SDDL: &str = "D:P(D;;GA;;;NU)(A;;GA;;;SY)(A;;0x120083;;;IU)";

/// The longest request line the service reads (newline included).
pub const MAX_REQUEST_BYTES: usize = 64;

/// The longest answer the app reads.
pub const MAX_ANSWER_BYTES: usize = 2048;

/// How long the service waits for a client's request line, and for the
/// client to take its answer, before it drops the connection (ms).
pub const CLIENT_TIMEOUT_MS: u64 = 2000;

/// The protocol version in every request and answer.
pub const VERSION: u32 = 1;

/// The highest disk number accepted (`\\.\PhysicalDrive<n>`).
pub const MAX_DISK: u32 = 4095;

/// The longest label passed on, in characters.
pub const MAX_LABEL_CHARS: usize = 255;

/// One request: which partition (disk number and start in bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadRequest {
    pub disk: u32,
    pub start: u64,
}

impl ReadRequest {
    /// The request line the app sends.
    pub fn line(&self) -> String {
        format!("fusabit-reader {VERSION} {} {}\n", self.disk, self.start)
    }
}

/// Parses one request line, strictly: the exact words, decimal numbers
/// without signs or leading zeros, a start on a whole 512-byte sector,
/// one newline at the end and nothing after it. Anything else is refused.
pub fn parse_request(bytes: &[u8]) -> Result<ReadRequest, String> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return Err("request too long".into());
    }
    let line = bytes
        .strip_suffix(b"\n")
        .ok_or("request does not end with a newline")?;
    if !line
        .iter()
        .all(|&c| c == b' ' || c.is_ascii_alphanumeric() || c == b'-')
    {
        return Err("request has characters outside the protocol".into());
    }
    let text = std::str::from_utf8(line).map_err(|_| "request is not text")?;
    let words: Vec<&str> = text.split(' ').collect();
    let [magic, version, disk, start] = words.as_slice() else {
        return Err("request does not have four words".into());
    };
    if *magic != "fusabit-reader" {
        return Err("not a reader request".into());
    }
    if *version != VERSION.to_string() {
        return Err(format!("protocol version {version} is not {VERSION}"));
    }
    let number = |w: &str, what: &str| -> Result<u64, String> {
        let ok = !w.is_empty()
            && w.len() <= 20
            && w.bytes().all(|c| c.is_ascii_digit())
            && (w == "0" || !w.starts_with('0'));
        ok.then(|| w.parse::<u64>().ok())
            .flatten()
            .ok_or_else(|| format!("{what} is not a plain number"))
    };
    let disk = number(disk, "the disk number")?;
    let start = number(start, "the start")?;
    if disk > u64::from(MAX_DISK) {
        return Err("no such disk number".into());
    }
    if start % 512 != 0 || start > i64::MAX as u64 {
        return Err("the start is not on a sector".into());
    }
    Ok(ReadRequest {
        disk: disk as u32,
        start,
    })
}

/// The service's answer: what the partition's first bytes say, or why
/// nothing was read. Only these four facts ever leave the service.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadAnswer {
    pub version: u32,
    /// [`FsKind::key`]; `None`: nothing recognised.
    pub fs: Option<String>,
    pub label: Option<String>,
    /// The partition's size in the service's own read of the table.
    pub size: u64,
    /// Bytes in use, when the file system's header says.
    pub used: Option<u64>,
    /// Why nothing was read (refused request, unreadable disk).
    pub error: Option<String>,
}

impl ReadAnswer {
    /// What was read from a partition of `size` bytes.
    pub fn found(found: Found, size: u64) -> ReadAnswer {
        ReadAnswer {
            version: VERSION,
            fs: found.fs.map(|f| f.key().to_string()),
            label: found.name.map(|n| clean_label(&n)),
            size,
            used: found.used,
            error: None,
        }
    }

    /// A refusal or failure; nothing about the partition.
    pub fn refused(why: impl Into<String>) -> ReadAnswer {
        ReadAnswer {
            version: VERSION,
            error: Some(why.into()),
            ..Default::default()
        }
    }
}

/// A label as passed on: no control characters, at most
/// [`MAX_LABEL_CHARS`] characters.
fn clean_label(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .take(MAX_LABEL_CHARS)
        .collect()
}

/// Puts an answer into the scanned partition it was asked for, only when
/// it is about that partition as scanned (same size), names a file system
/// core knows (never "Unknown" or "Unallocated", nothing for a partition
/// that is not [`crate::identify::needs_reading`]), and is not a refusal.
/// Returns whether anything changed.
pub fn apply_answer(p: &mut Partition, a: &ReadAnswer) -> bool {
    if a.version != VERSION || a.error.is_some() || a.size != p.size {
        return false;
    }
    if !crate::identify::needs_reading(p) {
        return false;
    }
    let Some(fs) = a.fs.as_deref().and_then(FsKind::from_key) else {
        return false;
    };
    if matches!(fs, FsKind::Unknown | FsKind::Unallocated) {
        return false;
    }
    crate::identify::apply(
        p,
        Found {
            fs: Some(fs),
            name: a
                .label
                .as_deref()
                .map(clean_label)
                .filter(|n| !n.is_empty()),
            used: a.used,
        },
    );
    true
}

#[cfg(test)]
#[path = "reader_tests.rs"]
mod tests;
