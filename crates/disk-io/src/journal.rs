//! Progress record of a partition move, kept outside the disk being
//! changed (on the Mac's own disk), so a move the disk's disconnection
//! interrupted can be finished when the same disk is connected again.
//!
//! A move copies the partition chunk by chunk, in the direction that never
//! overwrites data not yet copied (`raw::copy_verified`). When the old and
//! new places overlap, a chunk's own write can overwrite its source, so a
//! chunk half-written when the disk went away can't be read again from the
//! disk. Hence, for every chunk:
//!
//! 1. its data and checksum are written to `<name>.chunk` and flushed to
//!    the Mac's disk (`F_FULLFSYNC`);
//! 2. it is written to the disk, the disk's cache is flushed, and it is
//!    read back and compared;
//! 3. its index and checksum are appended to `<name>.log` and flushed.
//!
//! Resuming reads the log (which chunks are done, with the checksums the
//! final verification needs), writes the staged chunk again if the log
//! does not list it, and goes on with the next one. The log's header names
//! the move and the disk's partition-table identity (GPT disk GUID or MBR
//! signature), so it is never applied to another disk or move.
//!
//! Files: `<name>.log` (header + 12 bytes per chunk, no user data),
//! `<name>.chunk` (one chunk of the partition's data, readable only by
//! its owner). Both are removed when the move ends, or when it fails
//! before anything was written to the disk.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use fusabit_core::table::crc32;

static DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Where move records are kept. Set once by the helper; a move is refused
/// while it is unset.
pub fn set_dir(dir: PathBuf) {
    *DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
}

pub fn dir() -> Option<PathBuf> {
    DIR.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The record's file name (without extension) for one move.
pub fn name(disk_size: u64, from: u64, to: u64, len: u64) -> String {
    format!("move-{disk_size}-{from}-{to}-{len}")
}

/// A record of this move exists (its copy started and did not finish).
pub fn exists(dir: &Path, name: &str) -> bool {
    dir.join(format!("{name}.log")).exists()
}

/// Removes the record's files.
pub fn remove(dir: &Path, name: &str) {
    let _ = std::fs::remove_file(dir.join(format!("{name}.log")));
    let _ = std::fs::remove_file(dir.join(format!("{name}.chunk")));
}

const MAGIC: &[u8; 8] = b"FUSAMOV1";
const HEADER: usize = 64;
const ENTRY: usize = 12;

/// What the record is for: the move and the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub from: u64,
    pub to: u64,
    pub len: u64,
    pub chunk: u64,
    /// GPT disk GUID, or the MBR disk signature (first 4 bytes).
    pub table_id: [u8; 16],
}

impl Header {
    fn bytes(&self) -> [u8; HEADER] {
        let mut b = [0u8; HEADER];
        b[..8].copy_from_slice(MAGIC);
        b[8..16].copy_from_slice(&self.from.to_le_bytes());
        b[16..24].copy_from_slice(&self.to.to_le_bytes());
        b[24..32].copy_from_slice(&self.len.to_le_bytes());
        b[32..40].copy_from_slice(&self.chunk.to_le_bytes());
        b[40..56].copy_from_slice(&self.table_id);
        b
    }

    fn parse(b: &[u8]) -> Option<Header> {
        if b.len() < HEADER || &b[..8] != MAGIC {
            return None;
        }
        let n = |at: usize| u64::from_le_bytes(b[at..at + 8].try_into().unwrap());
        Some(Header {
            from: n(8),
            to: n(16),
            len: n(24),
            chunk: n(32),
            table_id: b[40..56].try_into().unwrap(),
        })
    }

    /// Number of chunks.
    pub fn chunks(&self) -> u64 {
        self.len.div_ceil(self.chunk)
    }

    /// The chunk copied `k`-th: front first when moving left, back first
    /// when moving right.
    pub fn order(&self, k: u64) -> u64 {
        if self.to < self.from {
            k
        } else {
            self.chunks() - 1 - k
        }
    }
}

/// An open move record.
pub struct Journal {
    log: File,
    chunk: File,
    pub header: Header,
    /// Checksums of the chunks copied so far, by chunk index.
    pub sums: Vec<Option<u32>>,
    /// Chunks copied so far (in copy order).
    pub done: u64,
    /// A chunk staged but not logged: (index, its data).
    pub staged: Option<(u64, Vec<u8>)>,
}

fn io(what: &str, e: std::io::Error) -> String {
    format!("the move's progress record: {what}: {e}")
}

impl Journal {
    /// Starts a new record. Fails if one exists already.
    pub fn create(dir: &Path, name: &str, header: Header) -> Result<Journal, String> {
        std::fs::create_dir_all(dir).map_err(|e| io("create its folder", e))?;
        let mut log = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o644)
            .open(dir.join(format!("{name}.log")))
            .map_err(|e| io("create", e))?;
        let chunk = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(dir.join(format!("{name}.chunk")))
            .map_err(|e| io("create", e))?;
        log.write_all(&header.bytes())
            .and_then(|_| log.sync_all())
            .map_err(|e| io("write", e))?;
        Ok(Journal {
            log,
            chunk,
            header,
            sums: vec![None; header.chunks() as usize],
            done: 0,
            staged: None,
        })
    }

    /// Opens the record of an interrupted move; it must describe exactly
    /// this move on a disk with this table identity.
    pub fn open(dir: &Path, name: &str, expected: Header) -> Result<Journal, String> {
        let open = |ext: &str| {
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(dir.join(format!("{name}.{ext}")))
                .map_err(|e| io("open", e))
        };
        let mut log = open("log")?;
        let mut bytes = Vec::new();
        log.read_to_end(&mut bytes).map_err(|e| io("read", e))?;
        let header = Header::parse(&bytes).ok_or("the move's progress record is not readable")?;
        if header != expected {
            return Err(
                "the move's progress record is for another move or another disk; nothing was changed"
                    .into(),
            );
        }
        let mut sums = vec![None; header.chunks() as usize];
        let mut done = 0u64;
        // Whole entries only: a torn last entry is ignored (that chunk is
        // still staged and is written again).
        for e in bytes[HEADER..].chunks_exact(ENTRY) {
            let index = u64::from_le_bytes(e[..8].try_into().unwrap());
            let sum = u32::from_le_bytes(e[8..12].try_into().unwrap());
            if done >= header.chunks() || index != header.order(done) {
                return Err("the move's progress record is damaged".into());
            }
            sums[index as usize] = Some(sum);
            done += 1;
        }
        let valid = (HEADER + done as usize * ENTRY) as u64;
        log.set_len(valid).map_err(|e| io("write", e))?;
        let mut chunk = open("chunk")?;
        let mut staged_bytes = Vec::new();
        chunk
            .read_to_end(&mut staged_bytes)
            .map_err(|e| io("read", e))?;
        let staged = (staged_bytes.len() >= 20)
            .then(|| {
                let index = u64::from_le_bytes(staged_bytes[..8].try_into().unwrap());
                let n = u64::from_le_bytes(staged_bytes[8..16].try_into().unwrap()) as usize;
                let sum = u32::from_le_bytes(staged_bytes[16..20].try_into().unwrap());
                let data = staged_bytes.get(20..20 + n)?;
                // Only the next chunk, and only if completely staged.
                (done < header.chunks() && index == header.order(done) && crc32(data) == sum)
                    .then(|| (index, data.to_vec()))
            })
            .flatten();
        Ok(Journal {
            log,
            chunk,
            header,
            sums,
            done,
            staged,
        })
    }

    /// Step 1: keeps chunk `index`'s data on the Mac's disk before it is
    /// written to the disk being changed.
    pub fn stage(&mut self, index: u64, data: &[u8]) -> Result<(), String> {
        let mut b = Vec::with_capacity(20 + data.len());
        b.extend_from_slice(&index.to_le_bytes());
        b.extend_from_slice(&(data.len() as u64).to_le_bytes());
        b.extend_from_slice(&crc32(data).to_le_bytes());
        b.extend_from_slice(data);
        self.chunk
            .set_len(0)
            .and_then(|_| self.chunk.write_all_at(&b, 0))
            .and_then(|_| self.chunk.sync_all())
            .map_err(|e| io("write", e))
    }

    /// Step 3: chunk `index` is on the disk and verified.
    pub fn commit(&mut self, index: u64, sum: u32) -> Result<(), String> {
        let mut e = [0u8; ENTRY];
        e[..8].copy_from_slice(&index.to_le_bytes());
        e[8..].copy_from_slice(&sum.to_le_bytes());
        let at = (HEADER + self.done as usize * ENTRY) as u64;
        self.log
            .write_all_at(&e, at)
            .and_then(|_| self.log.sync_all())
            .map_err(|e| io("write", e))?;
        self.sums[index as usize] = Some(sum);
        self.done += 1;
        self.staged = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fusabit-journal-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn header(from: u64, to: u64) -> Header {
        Header {
            from,
            to,
            len: 10 * 4096 + 100,
            chunk: 4096,
            table_id: [7; 16],
        }
    }

    #[test]
    fn keeps_progress_and_the_staged_chunk() {
        let d = dir("progress");
        let h = header(1 << 20, 1 << 21);
        assert_eq!(h.chunks(), 11);
        assert_eq!(h.order(0), 10, "moving right: back first");
        let mut j = Journal::create(&d, "m", h).unwrap();
        assert!(Journal::create(&d, "m", h).is_err(), "never two records");
        j.stage(10, b"last").unwrap();
        j.commit(10, crc32(b"last")).unwrap();
        j.stage(9, b"ninth").unwrap();
        drop(j);
        let j = Journal::open(&d, "m", h).unwrap();
        assert_eq!(j.done, 1);
        assert_eq!(j.sums[10], Some(crc32(b"last")));
        assert_eq!(j.staged, Some((9, b"ninth".to_vec())));
        // Another move or another disk: refused.
        let other = Header {
            table_id: [8; 16],
            ..h
        };
        assert!(Journal::open(&d, "m", other).is_err());
        assert!(exists(&d, "m"));
        remove(&d, "m");
        assert!(!exists(&d, "m"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_torn_log_entry_or_staged_chunk_is_ignored() {
        let d = dir("torn");
        let h = header(1 << 21, 1 << 20);
        let mut j = Journal::create(&d, "m", h).unwrap();
        j.stage(0, b"zero").unwrap();
        j.commit(0, crc32(b"zero")).unwrap();
        j.stage(1, b"one").unwrap();
        drop(j);
        // Half an entry, and a staged chunk cut short.
        let mut log = OpenOptions::new()
            .append(true)
            .open(d.join("m.log"))
            .unwrap();
        log.write_all(&[1, 0, 0]).unwrap();
        let chunk = OpenOptions::new()
            .write(true)
            .open(d.join("m.chunk"))
            .unwrap();
        chunk.set_len(21).unwrap();
        let j = Journal::open(&d, "m", h).unwrap();
        assert_eq!(j.done, 1);
        assert_eq!(j.staged, None);
        let _ = std::fs::remove_dir_all(&d);
    }
}
