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
//! Only the chunks that hold data the file system uses are copied
//! (`fusabit_core::alloc`); the log keeps that map right after its header,
//! since the allocation data itself may be overwritten by the move.
//!
//! Files: `<name>.log` (header, the map of chunks to copy, then 12 bytes
//! per chunk copied, no user data),
//! `<name>.chunk` (one chunk of the partition's data, readable only by
//! its owner). Both are removed when the move ends, or when it fails
//! before anything was written to the disk.

use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{FileExt, OpenOptionsExt};

#[cfg(windows)]
use crate::win::FileExt;

/// Windows: the record's folder (`%ProgramData%`, as administrator) has
/// the folder's own permissions; there are no Unix modes.
#[cfg(windows)]
trait OpenOptionsExt {
    fn mode(&mut self, _mode: u32) -> &mut Self;
}

#[cfg(windows)]
impl OpenOptionsExt for OpenOptions {
    fn mode(&mut self, _mode: u32) -> &mut Self {
        self
    }
}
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

const MAGIC: &[u8; 8] = b"FUSAMOV2";
/// Records of the first version copied every chunk and have no map.
const MAGIC_V1: &[u8; 8] = b"FUSAMOV1";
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
    fn bytes(&self, map: &[u8]) -> [u8; HEADER] {
        let mut b = [0u8; HEADER];
        b[..8].copy_from_slice(MAGIC);
        b[56..60].copy_from_slice(&crc32(map).to_le_bytes());
        b[8..16].copy_from_slice(&self.from.to_le_bytes());
        b[16..24].copy_from_slice(&self.to.to_le_bytes());
        b[24..32].copy_from_slice(&self.len.to_le_bytes());
        b[32..40].copy_from_slice(&self.chunk.to_le_bytes());
        b[40..56].copy_from_slice(&self.table_id);
        b
    }

    fn parse(b: &[u8]) -> Option<Header> {
        if b.len() < HEADER || (&b[..8] != MAGIC && &b[..8] != MAGIC_V1) {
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

    /// The chunks to copy (`used`), in copy order: front first when moving
    /// left, back first when moving right.
    pub fn plan(&self, used: &[bool]) -> Vec<u64> {
        let mut p: Vec<u64> = (0..self.chunks())
            .filter(|&i| used.get(i as usize).copied().unwrap_or(true))
            .collect();
        if self.to > self.from {
            p.reverse();
        }
        p
    }
}

fn map_bytes(used: &[bool]) -> Vec<u8> {
    let mut m = vec![0u8; used.len().div_ceil(8)];
    for (i, &u) in used.iter().enumerate() {
        if u {
            m[i / 8] |= 1 << (i % 8);
        }
    }
    m
}

/// An open move record.
pub struct Journal {
    log: File,
    chunk: File,
    pub header: Header,
    /// Which chunks are copied (the rest holds nothing the file system
    /// uses).
    pub used: Vec<bool>,
    /// The chunks to copy, in copy order.
    pub plan: Vec<u64>,
    /// Where the log's entries start.
    entries: usize,
    /// Checksums of the chunks copied so far, by chunk index.
    pub sums: Vec<Option<u32>>,
    /// Chunks copied so far (the first `done` of `plan`).
    pub done: u64,
    /// A chunk staged but not logged: (index, its data).
    pub staged: Option<(u64, Vec<u8>)>,
}

fn io(what: &str, e: std::io::Error) -> String {
    format!("the move's progress record: {what}: {e}")
}

impl Journal {
    /// Starts a new record of a move that copies the chunks marked in
    /// `used`. Fails if one exists already.
    pub fn create(
        dir: &Path,
        name: &str,
        header: Header,
        used: &[bool],
    ) -> Result<Journal, String> {
        if used.len() as u64 != header.chunks() {
            return Err("the move's chunk map does not fit the move".into());
        }
        let map = map_bytes(used);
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
        log.write_all(&header.bytes(&map))
            .and_then(|_| log.write_all(&map))
            .and_then(|_| log.sync_all())
            .map_err(|e| io("write", e))?;
        Ok(Journal {
            log,
            chunk,
            header,
            used: used.to_vec(),
            plan: header.plan(used),
            entries: HEADER + map.len(),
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
        let n = header.chunks() as usize;
        let (used, entries) = if &bytes[..8] == MAGIC_V1 {
            (vec![true; n], HEADER)
        } else {
            let map = bytes
                .get(HEADER..HEADER + n.div_ceil(8))
                .filter(|m| crc32(m).to_le_bytes() == bytes[56..60])
                .ok_or("the move's progress record is damaged")?;
            let used: Vec<bool> = (0..n).map(|i| map[i / 8] >> (i % 8) & 1 == 1).collect();
            (used, HEADER + map.len())
        };
        let plan = header.plan(&used);
        let mut sums = vec![None; n];
        let mut done = 0u64;
        // Whole entries only: a torn last entry is ignored (that chunk is
        // still staged and is written again).
        for e in bytes[entries..].chunks_exact(ENTRY) {
            let index = u64::from_le_bytes(e[..8].try_into().unwrap());
            let sum = u32::from_le_bytes(e[8..12].try_into().unwrap());
            if plan.get(done as usize) != Some(&index) {
                return Err("the move's progress record is damaged".into());
            }
            sums[index as usize] = Some(sum);
            done += 1;
        }
        let valid = (entries + done as usize * ENTRY) as u64;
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
                (plan.get(done as usize) == Some(&index) && crc32(data) == sum)
                    .then(|| (index, data.to_vec()))
            })
            .flatten();
        Ok(Journal {
            log,
            chunk,
            header,
            used,
            plan,
            entries,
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
        let at = (self.entries + self.done as usize * ENTRY) as u64;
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
        let all = vec![true; 11];
        assert_eq!(h.plan(&all)[0], 10, "moving right: back first");
        let mut j = Journal::create(&d, "m", h, &all).unwrap();
        assert!(
            Journal::create(&d, "m", h, &all).is_err(),
            "never two records"
        );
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
        let mut j = Journal::create(&d, "m", h, &[true; 11]).unwrap();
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

    #[test]
    fn keeps_the_map_of_chunks_to_copy() {
        let d = dir("map");
        let h = header(1 << 20, 1 << 21);
        let mut used = vec![false; 11];
        for i in [0, 3, 4, 10] {
            used[i] = true;
        }
        assert_eq!(h.plan(&used), vec![10, 4, 3, 0]);
        let mut j = Journal::create(&d, "m", h, &used).unwrap();
        j.stage(10, b"ten").unwrap();
        j.commit(10, crc32(b"ten")).unwrap();
        j.stage(4, b"four").unwrap();
        drop(j);
        let j = Journal::open(&d, "m", h).unwrap();
        assert_eq!(j.used, used);
        assert_eq!(j.plan, vec![10, 4, 3, 0]);
        assert_eq!(j.done, 1);
        assert_eq!(j.staged, Some((4, b"four".to_vec())));
        drop(j);
        // A damaged map is refused.
        let f = OpenOptions::new()
            .write(true)
            .open(d.join("m.log"))
            .unwrap();
        f.write_all_at(&[0xFF], HEADER as u64).unwrap();
        assert!(Journal::open(&d, "m", h).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn reads_records_of_the_first_version() {
        let d = dir("v1");
        let h = header(1 << 21, 1 << 20);
        std::fs::create_dir_all(&d).unwrap();
        let mut b = h.bytes(&[]).to_vec();
        b[..8].copy_from_slice(MAGIC_V1);
        b[56..60].fill(0);
        b.extend_from_slice(&0u64.to_le_bytes());
        b.extend_from_slice(&crc32(b"zero").to_le_bytes());
        std::fs::write(d.join("m.log"), b).unwrap();
        std::fs::write(d.join("m.chunk"), b"").unwrap();
        let j = Journal::open(&d, "m", h).unwrap();
        assert_eq!(j.used, vec![true; 11]);
        assert_eq!(j.done, 1);
        let _ = std::fs::remove_dir_all(&d);
    }
}
