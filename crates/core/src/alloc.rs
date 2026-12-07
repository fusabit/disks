//! What a file system really uses, read from its own allocation data, and
//! whether it holds any files. Pure: `disk-io` passes a reader for the
//! partition's bytes (offsets from the partition's start).
//!
//! - [`used_ranges`]: the byte ranges a move must copy. ext2/3/4 (block
//!   bitmaps; groups whose bitmap was never written count their own
//!   metadata, as e2fsprogs does), NTFS (`$Bitmap`), FAT12/16/32 (the
//!   FAT), exFAT (its allocation bitmap) and HFS+ (its allocation file).
//!   The space before the first data cluster (boot sectors, FATs, root
//!   directory) always counts as used. Anything unexpected is an error:
//!   the caller then copies the whole partition.
//! - [`has_files`]: `Some(false)` only when the file system provably holds
//!   no files or folders of its own (only what macOS or Windows add, such
//!   as `.fseventsd` or `System Volume Information`, and empty trash
//!   folders). Anything unexpected is `None` (unknown), never "empty".

use crate::probe::{self, PROBE_LEN};
use crate::FsKind;

/// Reads `len` bytes at `offset` from the start of the partition.
pub type Reader<'a> = dyn FnMut(u64, usize) -> Result<Vec<u8>, String> + 'a;

fn u16le(b: &[u8], at: usize) -> u64 {
    u16::from_le_bytes([b[at], b[at + 1]]) as u64
}
fn u32le(b: &[u8], at: usize) -> u64 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap()) as u64
}
fn u64le(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}
fn u16be(b: &[u8], at: usize) -> u64 {
    u16::from_be_bytes([b[at], b[at + 1]]) as u64
}
fn u32be(b: &[u8], at: usize) -> u64 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap()) as u64
}

fn bad(what: &str) -> String {
    format!("unexpected {what}")
}

/// Byte ranges `[start, end)`, sorted and merged.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Ranges(Vec<(u64, u64)>);

impl Ranges {
    pub fn add(&mut self, start: u64, end: u64) {
        if end <= start {
            return;
        }
        match self.0.last_mut() {
            Some(last) if start >= last.0 && start <= last.1 => last.1 = last.1.max(end),
            _ => self.0.push((start, end)),
        }
    }

    /// Sorted, merged, and cut to `len`.
    pub fn finish(mut self, len: u64) -> Vec<(u64, u64)> {
        self.0.sort_unstable();
        let mut out: Vec<(u64, u64)> = Vec::with_capacity(self.0.len());
        for (s, e) in self.0 {
            let (s, e) = (s.min(len), e.min(len));
            if e <= s {
                continue;
            }
            match out.last_mut() {
                Some(last) if s <= last.1 => last.1 = last.1.max(e),
                _ => out.push((s, e)),
            }
        }
        out
    }

    /// Units set in an allocation bitmap: bit `i` (LSB first, or MSB first
    /// for HFS+) is unit `i`, `unit` bytes each from byte `base`. Only the
    /// first `count` bits count.
    pub fn bits(&mut self, bitmap: &[u8], count: u64, msb_first: bool, unit: u64, base: u64) {
        let mut run: Option<u64> = None;
        let count = count.min(bitmap.len() as u64 * 8);
        let mut i = 0u64;
        while i < count {
            let byte = bitmap[(i / 8) as usize];
            if i % 8 == 0 && i + 8 <= count && (byte == 0 || byte == 0xFF) {
                match (byte, run) {
                    (0, Some(s)) => {
                        self.add(base + s * unit, base + i * unit);
                        run = None;
                    }
                    (0xFF, None) => run = Some(i),
                    _ => {}
                }
                i += 8;
                continue;
            }
            let bit = if msb_first { 7 - i % 8 } else { i % 8 };
            let set = byte >> bit & 1 == 1;
            match (set, run) {
                (true, None) => run = Some(i),
                (false, Some(s)) => {
                    self.add(base + s * unit, base + i * unit);
                    run = None;
                }
                _ => {}
            }
            i += 1;
        }
        if let Some(s) = run {
            self.add(base + s * unit, base + count * unit);
        }
    }
}

/// Which `chunk`-sized pieces of a `len`-byte partition hold used bytes.
/// The first and last piece always count (boot sectors and their backups).
pub fn used_chunks(ranges: &[(u64, u64)], len: u64, chunk: u64) -> Vec<bool> {
    let n = len.div_ceil(chunk) as usize;
    let mut used = vec![false; n];
    for &(s, e) in ranges {
        let (s, e) = (s.min(len), e.min(len));
        if e > s {
            for c in (s / chunk)..e.div_ceil(chunk) {
                used[c as usize] = true;
            }
        }
    }
    if n > 0 {
        used[0] = true;
        used[n - 1] = true;
    }
    used
}

/// The file system at the start of a partition and the byte ranges it
/// uses (within the partition's first `len` bytes).
pub fn used_ranges(len: u64, read: &mut Reader) -> Result<(FsKind, Vec<(u64, u64)>), String> {
    let start = read(0, PROBE_LEN)?;
    let kind = probe::detect_fs(&start).ok_or("no file system we can read")?;
    let mut r = Ranges::default();
    match kind {
        FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4 => ext_used(&start, read, &mut r)?,
        FsKind::Ntfs => ntfs_used(&start, read, &mut r)?,
        FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 => fat_used(&start, read, &mut r)?,
        FsKind::Exfat => exfat_used(&start, read, &mut r)?,
        FsKind::HfsPlus => hfs_used(&start, len, read, &mut r)?,
        k => return Err(format!("{} allocation data is not read", k.label())),
    }
    Ok((kind, r.finish(len)))
}

/// Whether the file system holds files or folders of its own (see the
/// module documentation). `None`: unknown.
pub fn has_files(read: &mut Reader) -> Option<bool> {
    let start = read(0, PROBE_LEN).ok()?;
    let res = match probe::detect_fs(&start)? {
        FsKind::Ext2 | FsKind::Ext3 | FsKind::Ext4 => ext_has_files(&start, read),
        FsKind::Ntfs => ntfs_has_files(&start, read),
        FsKind::Fat12 | FsKind::Fat16 | FsKind::Fat32 => fat_has_files(&start, read),
        FsKind::Exfat => exfat_has_files(&start, read),
        FsKind::HfsPlus => hfs_has_files(&start, read),
        _ => return None,
    };
    res.ok()
}

// ---------------------------------------------------------------------
// Names macOS, Windows and Linux put on a volume by themselves.

/// Folders and files the system adds: never the user's files.
fn system_name(name: &str) -> bool {
    matches!(
        name,
        ".fseventsd"
            | ".Spotlight-V100"
            | ".TemporaryItems"
            | ".DS_Store"
            | ".metadata_never_index"
            | ".VolumeIcon.icns"
            | "System Volume Information"
            | "lost+found"
    ) || name.starts_with("._")
}

/// Trash folders: empty ones don't count; anything in them does.
fn trash_name(name: &str) -> bool {
    name == ".Trashes" || name == "$RECYCLE.BIN" || name.starts_with(".Trash-")
}

/// One entry of a directory, for [`dir_has_files`].
pub struct Entry {
    pub name: String,
    pub dir: bool,
    /// Where its own entries are (up to the caller).
    pub location: u64,
    pub len: u64,
}

/// A directory holds user files unless every entry is a system name, or
/// a trash folder (and its subfolders) without files. `in_trash`: inside
/// a trash folder, only folders are allowed.
pub fn dir_has_files(
    entries: Vec<Entry>,
    in_trash: bool,
    depth: u32,
    list: &mut dyn FnMut(&Entry) -> Result<Vec<Entry>, String>,
) -> Result<bool, String> {
    if depth > 8 {
        return Ok(true);
    }
    for e in entries {
        if e.name == "." || e.name == ".." {
            continue;
        }
        if !in_trash && system_name(&e.name) {
            continue;
        }
        // Finder's own files inside a trash folder (AppleDouble "._"
        // files come with folders as well as files).
        if in_trash && (e.name == ".DS_Store" || e.name.starts_with("._")) {
            continue;
        }
        if e.dir && (in_trash || trash_name(&e.name)) {
            let inner = list(&e)?;
            if dir_has_files(inner, true, depth + 1, list)? {
                return Ok(true);
            }
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

// ---------------------------------------------------------------------
// ext2/3/4

struct Ext {
    bs: u64,
    blocks: u64,
    first_data_block: u64,
    per_group: u64,
    groups: u64,
    desc_size: usize,
    gdt: Vec<u8>,
    gdt_blocks: u64,
    reserved_gdt: u64,
    inodes_count: u64,
    inodes_per_group: u64,
    inode_size: u64,
    first_ino: u64,
    compat: u64,
    ro_compat: u64,
    backup_bgs: [u64; 2],
}

const EXT_COMPAT_SPARSE_SUPER2: u64 = 0x200;
const EXT_COMPAT_ORPHAN_FILE: u64 = 0x1000;
const EXT_INCOMPAT_META_BG: u64 = 0x10;
const EXT_INCOMPAT_64BIT: u64 = 0x80;
const EXT_RO_SPARSE_SUPER: u64 = 0x1;
const EXT_RO_GDT_CSUM: u64 = 0x10;
const EXT_RO_BIGALLOC: u64 = 0x200;
const EXT_RO_METADATA_CSUM: u64 = 0x400;
const EXT_BG_BLOCK_UNINIT: u64 = 0x2;

fn ext_open(start: &[u8], read: &mut Reader) -> Result<Ext, String> {
    let sb = start.get(1024..2048).ok_or_else(|| bad("ext superblock"))?;
    if u16le(sb, 56) != 0xEF53 {
        return Err(bad("ext superblock"));
    }
    let log = u32le(sb, 24);
    if log > 6 {
        return Err(bad("ext block size"));
    }
    let bs = 1024u64 << log;
    let incompat = u32le(sb, 96);
    let ro_compat = u32le(sb, 100);
    if incompat & EXT_INCOMPAT_META_BG != 0 || ro_compat & EXT_RO_BIGALLOC != 0 {
        return Err("ext meta_bg and bigalloc are not read".into());
    }
    let is64 = incompat & EXT_INCOMPAT_64BIT != 0;
    let blocks = u32le(sb, 4) | if is64 { u32le(sb, 336) << 32 } else { 0 };
    let first_data_block = u32le(sb, 20);
    let per_group = u32le(sb, 32);
    let rev = u32le(sb, 76);
    let desc_size = if is64 { u16le(sb, 254).max(32) } else { 32 } as usize;
    if per_group == 0 || per_group > bs * 8 || blocks <= first_data_block || desc_size > 1024 {
        return Err(bad("ext geometry"));
    }
    let groups = (blocks - first_data_block).div_ceil(per_group);
    let gdt_len = groups * desc_size as u64;
    let gdt_blocks = gdt_len.div_ceil(bs);
    if gdt_len > 256 * 1024 * 1024 {
        return Err(bad("ext group count"));
    }
    let gdt = read((first_data_block + 1) * bs, gdt_len as usize)?;
    Ok(Ext {
        bs,
        blocks,
        first_data_block,
        per_group,
        groups,
        desc_size,
        gdt,
        gdt_blocks,
        reserved_gdt: u16le(sb, 206),
        inodes_count: u32le(sb, 0),
        inodes_per_group: u32le(sb, 40),
        inode_size: if rev >= 1 { u16le(sb, 88) } else { 128 },
        first_ino: if rev >= 1 { u32le(sb, 84) } else { 11 },
        compat: u32le(sb, 92),
        ro_compat,
        backup_bgs: [u32le(sb, 588), u32le(sb, 592)],
    })
}

impl Ext {
    fn desc(&self, g: u64) -> &[u8] {
        let at = g as usize * self.desc_size;
        &self.gdt[at..at + self.desc_size]
    }

    fn field(&self, g: u64, lo: usize, hi: usize) -> u64 {
        let d = self.desc(g);
        u32le(d, lo)
            | if self.desc_size >= 64 {
                u32le(d, hi) << 32
            } else {
                0
            }
    }

    /// Whether group `g` has a superblock and descriptor-table copy.
    fn has_super(&self, g: u64) -> bool {
        if g == 0 {
            return true;
        }
        if self.compat & EXT_COMPAT_SPARSE_SUPER2 != 0 {
            return g == self.backup_bgs[0] || g == self.backup_bgs[1];
        }
        if self.ro_compat & EXT_RO_SPARSE_SUPER == 0 || g == 1 {
            return true;
        }
        [3u64, 5, 7].iter().any(|&b| {
            let mut p = b;
            while p < g {
                p *= b;
            }
            p == g
        })
    }

    fn csum(&self) -> bool {
        self.ro_compat & (EXT_RO_GDT_CSUM | EXT_RO_METADATA_CSUM) != 0
    }
}

fn ext_used(start: &[u8], read: &mut Reader, r: &mut Ranges) -> Result<(), String> {
    let e = ext_open(start, read)?;
    let bs = e.bs;
    let itable_blocks = (e.inodes_per_group * e.inode_size).div_ceil(bs);
    // Everything up to the end of the reserved descriptor blocks.
    r.add(
        0,
        (e.first_data_block + 1 + e.gdt_blocks + e.reserved_gdt) * bs,
    );
    // Every group's own metadata, wherever flex_bg put it; and its copy of
    // the superblock and descriptors.
    let mut meta = Ranges::default();
    for g in 0..e.groups {
        let bb = e.field(g, 0, 32);
        let ib = e.field(g, 4, 36);
        let it = e.field(g, 8, 40);
        for (b, n) in [(bb, 1), (ib, 1), (it, itable_blocks)] {
            if b == 0 || b + n > e.blocks {
                return Err(bad("ext group descriptor"));
            }
            meta.add(b * bs, (b + n) * bs);
        }
        if e.has_super(g) {
            let s = e.first_data_block + g * e.per_group;
            meta.add(s * bs, (s + 1 + e.gdt_blocks + e.reserved_gdt) * bs);
        }
    }
    for (s, t) in meta.finish(u64::MAX) {
        r.add(s, t);
    }
    for g in 0..e.groups {
        let flags = u16le(e.desc(g), 18);
        if e.csum() && flags & EXT_BG_BLOCK_UNINIT != 0 {
            continue;
        }
        let first = e.first_data_block + g * e.per_group;
        let count = e.per_group.min(e.blocks - first);
        let bitmap = read(e.field(g, 0, 32) * bs, count.div_ceil(8) as usize)?;
        r.bits(&bitmap, count, false, bs, first * bs);
    }
    Ok(())
}

fn ext_has_files(start: &[u8], read: &mut Reader) -> Result<bool, String> {
    let e = ext_open(start, read)?;
    let mut free = 0u64;
    for g in 0..e.groups {
        let d = e.desc(g);
        free += u16le(d, 14)
            | if e.desc_size >= 64 {
                u16le(d, 46) << 16
            } else {
                0
            };
    }
    let used = e
        .inodes_count
        .checked_sub(free)
        .ok_or_else(|| bad("ext inode count"))?;
    // Inodes 1 to first_ino - 1 are reserved, first_ino is lost+found;
    // with orphan_file, the next one is that file.
    let system = e.first_ino + u64::from(e.compat & EXT_COMPAT_ORPHAN_FILE != 0);
    Ok(used > system)
}

// ---------------------------------------------------------------------
// NTFS

struct Ntfs {
    bps: u64,
    cluster: u64,
    total_sectors: u64,
    record: u64,
    /// `$MFT`'s own data runs: (LCN, clusters).
    mft_runs: Vec<(u64, u64)>,
}

/// Data runs of a non-resident attribute: (LCN, clusters). Sparse runs
/// are an error (nothing we read is sparse).
pub fn ntfs_runlist(b: &[u8]) -> Result<Vec<(u64, u64)>, String> {
    let mut runs = Vec::new();
    let mut at = 0usize;
    let mut lcn: i64 = 0;
    while at < b.len() && b[at] != 0 {
        let h = b[at];
        let (ln, on) = ((h & 0x0F) as usize, (h >> 4) as usize);
        if ln == 0 || ln > 8 || on > 8 || at + 1 + ln + on > b.len() {
            return Err(bad("NTFS data run"));
        }
        let mut count = 0u64;
        for i in 0..ln {
            count |= (b[at + 1 + i] as u64) << (8 * i);
        }
        if on == 0 {
            return Err("sparse NTFS data run".into());
        }
        let mut delta: i64 = 0;
        for i in 0..on {
            delta |= (b[at + 1 + ln + i] as i64) << (8 * i);
        }
        if b[at + ln + on] & 0x80 != 0 && on < 8 {
            delta -= 1i64 << (8 * on);
        }
        lcn += delta;
        if lcn < 0 {
            return Err(bad("NTFS data run"));
        }
        runs.push((lcn as u64, count));
        at += 1 + ln + on;
    }
    Ok(runs)
}

/// Undoes the update sequence ("fixups") of an MFT record in place.
pub fn ntfs_fixup(rec: &mut [u8]) -> Result<(), String> {
    if rec.len() < 48 || &rec[..4] != b"FILE" {
        return Err(bad("MFT record"));
    }
    let ofs = u16le(rec, 4) as usize;
    let n = u16le(rec, 6) as usize;
    if n == 0 || ofs + 2 * n > rec.len() || (n - 1) * 512 > rec.len() {
        return Err(bad("MFT record"));
    }
    let usn = [rec[ofs], rec[ofs + 1]];
    for i in 1..n {
        let end = i * 512 - 2;
        if rec[end..end + 2] != usn {
            return Err("torn MFT record".into());
        }
        rec[end] = rec[ofs + 2 * i];
        rec[end + 1] = rec[ofs + 2 * i + 1];
    }
    Ok(())
}

/// One attribute of an MFT record.
struct Attr<'a> {
    kind: u32,
    named: bool,
    resident: bool,
    body: &'a [u8],
}

fn ntfs_attrs(rec: &[u8]) -> Result<Vec<Attr<'_>>, String> {
    let mut out = Vec::new();
    let mut at = u16le(rec, 20) as usize;
    while at + 16 <= rec.len() {
        let kind = u32le(rec, at) as u32;
        if kind == 0xFFFF_FFFF {
            return Ok(out);
        }
        let len = u32le(rec, at + 4) as usize;
        if len < 16 || at + len > rec.len() {
            break;
        }
        out.push(Attr {
            kind,
            named: rec[at + 9] != 0,
            resident: rec[at + 8] == 0,
            body: &rec[at..at + len],
        });
        at += len;
    }
    Err(bad("MFT record"))
}

impl Attr<'_> {
    fn value(&self) -> Result<&[u8], String> {
        let b = self.body;
        let (len, ofs) = (u32le(b, 16) as usize, u16le(b, 20) as usize);
        b.get(ofs..ofs + len).ok_or_else(|| bad("NTFS attribute"))
    }

    /// Runs and real size of a non-resident attribute that starts at VCN 0.
    fn runs(&self) -> Result<(Vec<(u64, u64)>, u64), String> {
        let b = self.body;
        if b.len() < 64 || u64le(b, 16) != 0 {
            return Err(bad("NTFS attribute"));
        }
        let ofs = u16le(b, 32) as usize;
        Ok((ntfs_runlist(b.get(ofs..).unwrap_or(&[]))?, u64le(b, 48)))
    }
}

fn ntfs_open(start: &[u8], read: &mut Reader) -> Result<Ntfs, String> {
    let bps = u16le(start, 11);
    let spc = match start[13] {
        n if n > 0x80 => 1u64 << (256 - n as u32),
        n => n as u64,
    };
    if !matches!(bps, 512 | 1024 | 2048 | 4096) || spc == 0 || spc > 4096 {
        return Err(bad("NTFS boot sector"));
    }
    let cluster = bps * spc;
    let record = match start[64] as i8 {
        n if n > 0 => n as u64 * cluster,
        n if n > -32 => 1u64 << (-(n as i32)),
        _ => return Err(bad("NTFS record size")),
    };
    if !(512..=65536).contains(&record) {
        return Err(bad("NTFS record size"));
    }
    let mft = u64le(start, 48) * cluster;
    let mut rec = read(mft, record as usize)?;
    ntfs_fixup(&mut rec)?;
    let attrs = ntfs_attrs(&rec)?;
    let data = attrs
        .iter()
        .find(|a| a.kind == 0x80 && !a.named && !a.resident)
        .ok_or_else(|| bad("$MFT record"))?;
    let (mft_runs, _) = data.runs()?;
    Ok(Ntfs {
        bps,
        cluster,
        total_sectors: u64le(start, 40),
        record,
        mft_runs,
    })
}

impl Ntfs {
    /// Reads the data of a run list, `len` bytes.
    fn read_runs(
        &self,
        runs: &[(u64, u64)],
        len: u64,
        read: &mut Reader,
    ) -> Result<Vec<u8>, String> {
        if len > 512 * 1024 * 1024 {
            return Err(bad("NTFS attribute size"));
        }
        let mut out = Vec::with_capacity(len as usize);
        for &(lcn, n) in runs {
            if out.len() as u64 >= len {
                break;
            }
            let want = (n * self.cluster).min(len - out.len() as u64);
            out.extend(read(lcn * self.cluster, want as usize)?);
        }
        if (out.len() as u64) < len {
            return Err(bad("NTFS attribute size"));
        }
        Ok(out)
    }

    /// MFT record `n`, fixed up.
    fn record(&self, n: u64, read: &mut Reader) -> Result<Vec<u8>, String> {
        let mut at = n * self.record;
        for &(lcn, count) in &self.mft_runs {
            let bytes = count * self.cluster;
            if at < bytes {
                let mut rec = read(lcn * self.cluster + at, self.record as usize)?;
                ntfs_fixup(&mut rec)?;
                return Ok(rec);
            }
            at -= bytes;
        }
        Err(bad("MFT record number"))
    }

    /// The data of an unnamed attribute of `kind` in record `n`.
    fn attr_data(&self, n: u64, kind: u32, read: &mut Reader) -> Result<Vec<u8>, String> {
        let rec = self.record(n, read)?;
        let attrs = ntfs_attrs(&rec)?;
        let a = attrs
            .iter()
            .find(|a| a.kind == kind && !a.named)
            .ok_or_else(|| bad("MFT record"))?;
        if a.resident {
            return Ok(a.value()?.to_vec());
        }
        let (runs, size) = a.runs()?;
        self.read_runs(&runs, size, read)
    }
}

fn ntfs_used(start: &[u8], read: &mut Reader, r: &mut Ranges) -> Result<(), String> {
    let n = ntfs_open(start, read)?;
    let clusters = n.total_sectors * n.bps / n.cluster;
    let bitmap = n.attr_data(6, 0x80, read)?;
    if (bitmap.len() as u64) < clusters.div_ceil(8) {
        return Err(bad("$Bitmap size"));
    }
    r.add(0, n.cluster);
    r.bits(&bitmap, clusters, false, n.cluster, 0);
    // The backup boot sector, after the volume.
    let end = n.total_sectors * n.bps;
    r.add(end, end + n.bps);
    Ok(())
}

fn ntfs_has_files(start: &[u8], read: &mut Reader) -> Result<bool, String> {
    let n = ntfs_open(start, read)?;
    // $MFT's own $BITMAP: which records are in use.
    let rec0 = n.record(0, read)?;
    let attrs = ntfs_attrs(&rec0)?;
    let a = attrs
        .iter()
        .find(|a| a.kind == 0xB0 && !a.named)
        .ok_or_else(|| bad("$MFT record"))?;
    let in_use = if a.resident {
        a.value()?.to_vec()
    } else {
        let (runs, size) = a.runs()?;
        n.read_runs(&runs, size, read)?
    };
    // Records in use from 16 on, with their parent and name.
    struct Item {
        parent: u64,
        name: String,
        dir: bool,
    }
    let mut items = std::collections::HashMap::new();
    let mut count = 0;
    for (i, byte) in in_use.iter().enumerate() {
        for bit in 0..8 {
            let rn = (i * 8 + bit) as u64;
            // 16 to 23 are reserved for the MFT's own extension records.
            if byte >> bit & 1 == 0 || rn < 24 {
                continue;
            }
            count += 1;
            if count > 4096 {
                return Ok(true);
            }
            let rec = n.record(rn, read)?;
            let flags = u16le(&rec, 22);
            // Not in use, or an extension of another record.
            if flags & 1 == 0 || u64le(&rec, 32) & 0xFFFF_FFFF_FFFF != 0 {
                continue;
            }
            let mut best: Option<(u64, String)> = None;
            for a in ntfs_attrs(&rec)? {
                if a.kind != 0x30 || !a.resident {
                    continue;
                }
                let v = a.value()?;
                if v.len() < 66 {
                    return Err(bad("NTFS file name"));
                }
                let len = v[64] as usize;
                let space = v[65];
                let units: Vec<u16> = v
                    .get(66..66 + 2 * len)
                    .ok_or_else(|| bad("NTFS file name"))?
                    .chunks_exact(2)
                    .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    .collect();
                // Prefer the long name over the DOS one (namespace 2).
                if space != 2 || best.is_none() {
                    best = Some((
                        u64le(v, 0) & 0xFFFF_FFFF_FFFF,
                        String::from_utf16_lossy(&units),
                    ));
                }
            }
            let Some((parent, name)) = best else {
                // Its name is in another record: can't tell, so it counts.
                return Ok(true);
            };
            items.insert(
                rn,
                Item {
                    parent,
                    name,
                    dir: flags & 2 != 0,
                },
            );
        }
    }
    // A record counts unless it is under $Extend, a system folder, or is a
    // folder inside (or is) a trash folder.
    for (&rn, item) in &items {
        let mut trash = false;
        let mut system = false;
        let (mut cur, mut it) = (rn, item);
        let mut depth = 0;
        loop {
            if depth > 64 {
                return Ok(true);
            }
            depth += 1;
            if cur == 11 || it.name == ".DS_Store" {
                system = true;
                break;
            }
            if it.parent == 5 {
                system |= system_name(&it.name);
                trash |= trash_name(&it.name);
                break;
            }
            if it.parent < 16 {
                // Under a system file other than the root: $Extend's own.
                system |= it.parent == 11;
                break;
            }
            match items.get(&it.parent) {
                Some(p) => {
                    cur = it.parent;
                    it = p;
                }
                None => return Ok(true),
            }
        }
        if system {
            continue;
        }
        if trash && item.dir {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

// ---------------------------------------------------------------------
// FAT12/16/32

/// A file allocation table: read whole (to map a whole volume), or entry
/// by entry (to follow a few directory chains; the reader caches).
struct Table {
    at: u64,
    len: u64,
    data: Option<Vec<u8>>,
}

impl Table {
    fn open(at: u64, len: u64, whole: bool, read: &mut Reader) -> Result<Table, String> {
        if len > 512 * 1024 * 1024 {
            return Err(bad("FAT size"));
        }
        let data = if whole {
            Some(read(at, len as usize)?)
        } else {
            None
        };
        Ok(Table { at, len, data })
    }

    fn get(&self, off: u64, n: usize, read: &mut Reader) -> Result<Vec<u8>, String> {
        if off + n as u64 > self.len {
            return Err(bad("FAT entry"));
        }
        match &self.data {
            Some(d) => Ok(d[off as usize..off as usize + n].to_vec()),
            None => read(self.at + off, n),
        }
    }
}

struct Fat {
    cluster: u64,
    kind: FsKind,
    /// FAT #1.
    fat: Table,
    clusters: u64,
    root_at: u64,
    root_len: u64,
    root_cluster: u64,
    data_start: u64,
}

fn fat_open(start: &[u8], whole: bool, read: &mut Reader) -> Result<Fat, String> {
    let info = probe::parse_fat(start).ok_or_else(|| bad("FAT boot sector"))?;
    let b = start;
    let bps = u16le(b, 11);
    let reserved = u16le(b, 14);
    let fats = b[16] as u64;
    let root_entries = u16le(b, 17);
    let total = match u16le(b, 19) {
        0 => u32le(b, 32),
        n => n,
    };
    let fat_size = match u16le(b, 22) {
        0 => u32le(b, 36),
        n => n,
    };
    let root_at = (reserved + fats * fat_size) * bps;
    let root_len = root_entries * 32;
    let data_start = root_at + root_len.div_ceil(bps) * bps;
    let clusters = (total * bps - data_start) / info.cluster_size;
    let fat = Table::open(reserved * bps, fat_size * bps, whole, read)?;
    Ok(Fat {
        cluster: info.cluster_size,
        kind: info.kind,
        fat,
        clusters,
        root_at,
        root_len,
        root_cluster: u32le(b, 44),
        data_start,
    })
}

impl Fat {
    fn entry(&self, c: u64, read: &mut Reader) -> Result<u64, String> {
        let f = &self.fat;
        Ok(match self.kind {
            FsKind::Fat12 => {
                let v = u16le(&f.get(c + c / 2, 2, read)?, 0);
                if c % 2 == 0 {
                    v & 0xFFF
                } else {
                    v >> 4
                }
            }
            FsKind::Fat16 => u16le(&f.get(c * 2, 2, read)?, 0),
            _ => u32le(&f.get(c * 4, 4, read)?, 0) & 0x0FFF_FFFF,
        })
    }

    fn at(&self, c: u64) -> u64 {
        self.data_start + (c - 2) * self.cluster
    }

    /// The clusters of a chain.
    fn chain(&self, first: u64, read: &mut Reader) -> Result<Vec<u64>, String> {
        let mut out = Vec::new();
        let mut c = first;
        while (2..self.clusters + 2).contains(&c) {
            if out.len() > 4096 {
                return Err(bad("directory size"));
            }
            out.push(c);
            c = self.entry(c, read)?;
        }
        Ok(out)
    }

    fn read_chain(&self, first: u64, read: &mut Reader) -> Result<Vec<u8>, String> {
        let chain = self.chain(first, read)?;
        if chain.is_empty() || chain.len() > 4096 {
            return Err(bad("directory"));
        }
        let mut out = Vec::new();
        for c in chain {
            out.extend(read(self.at(c), self.cluster as usize)?);
        }
        Ok(out)
    }
}

fn fat_used(start: &[u8], read: &mut Reader, r: &mut Ranges) -> Result<(), String> {
    let f = fat_open(start, true, read)?;
    r.add(0, f.data_start);
    let mut run: Option<u64> = None;
    for c in 2..f.clusters + 2 {
        let used = f.entry(c, read)? != 0;
        match (used, run) {
            (true, None) => run = Some(c),
            (false, Some(s)) => {
                r.add(f.at(s), f.at(c));
                run = None;
            }
            _ => {}
        }
    }
    if let Some(s) = run {
        r.add(f.at(s), f.at(f.clusters + 2));
    }
    Ok(())
}

/// Entries of a FAT directory (long names joined).
fn fat_entries(data: &[u8]) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut long: Vec<(u8, Vec<u16>)> = Vec::new();
    for e in data.chunks_exact(32) {
        match e[0] {
            0 => break,
            0xE5 => {
                long.clear();
                continue;
            }
            _ => {}
        }
        let attr = e[11];
        if attr & 0x3F == 0x0F {
            let mut units = Vec::with_capacity(13);
            for r in [1..11, 14..26, 28..32] {
                units.extend(
                    e[r].chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]])),
                );
            }
            long.push((e[0] & 0x1F, units));
            continue;
        }
        if attr & 0x08 != 0 {
            long.clear();
            continue;
        }
        let name = if long.is_empty() {
            let base = String::from_utf8_lossy(&e[..8]).trim_end().to_string();
            let ext = String::from_utf8_lossy(&e[8..11]).trim_end().to_string();
            if ext.is_empty() {
                base
            } else {
                format!("{base}.{ext}")
            }
        } else {
            long.sort_by_key(|(seq, _)| *seq);
            let units: Vec<u16> = long
                .drain(..)
                .flat_map(|(_, u)| u)
                .take_while(|&u| u != 0 && u != 0xFFFF)
                .collect();
            String::from_utf16_lossy(&units)
        };
        let hi = if e.len() >= 22 { u16le(e, 20) } else { 0 };
        out.push(Entry {
            name,
            dir: attr & 0x10 != 0,
            location: hi << 16 | u16le(e, 26),
            len: 0,
        });
    }
    out
}

fn fat_has_files(start: &[u8], read: &mut Reader) -> Result<bool, String> {
    let f = fat_open(start, false, read)?;
    let root = if f.kind == FsKind::Fat32 {
        f.read_chain(f.root_cluster, read)?
    } else {
        read(f.root_at, f.root_len as usize)?
    };
    let mut list = |e: &Entry| -> Result<Vec<Entry>, String> {
        let first = if f.kind == FsKind::Fat32 {
            e.location
        } else {
            e.location & 0xFFFF
        };
        Ok(fat_entries(&f.read_chain(first, read)?))
    };
    dir_has_files(fat_entries(&root), false, 0, &mut list)
}

// ---------------------------------------------------------------------
// exFAT

struct Exfat {
    cluster: u64,
    heap: u64,
    clusters: u64,
    root: u64,
    fat: Table,
}

fn exfat_open(start: &[u8], read: &mut Reader) -> Result<Exfat, String> {
    let b = start;
    let (bps_shift, spc_shift) = (b[108] as u32, b[109] as u32);
    if !(9..=12).contains(&bps_shift) || bps_shift + spc_shift > 25 || b[110] != 1 {
        return Err(bad("exFAT boot sector"));
    }
    let bps = 1u64 << bps_shift;
    let fat_at = u32le(b, 80) * bps;
    let fat_len = u32le(b, 84) * bps;
    let clusters = u32le(b, 92);
    if fat_len < (clusters + 2) * 4 {
        return Err(bad("exFAT FAT size"));
    }
    let fat = Table::open(fat_at, fat_len, false, read)?;
    Ok(Exfat {
        cluster: bps << spc_shift,
        heap: u32le(b, 88) * bps,
        clusters,
        root: u32le(b, 96),
        fat,
    })
}

impl Exfat {
    fn at(&self, c: u64) -> u64 {
        self.heap + (c - 2) * self.cluster
    }

    fn valid(&self, c: u64) -> bool {
        (2..self.clusters + 2).contains(&c)
    }

    /// `n` clusters from `first`: by the FAT, or contiguous where it has
    /// no link (NoFatChain).
    fn next(&self, c: u64, read: &mut Reader) -> Result<u64, String> {
        Ok(u32le(&self.fat.get(c * 4, 4, read)?, 0))
    }

    fn clusters_of(
        &self,
        first: u64,
        n: u64,
        contiguous: bool,
        read: &mut Reader,
    ) -> Result<Vec<u64>, String> {
        let mut out = Vec::new();
        let mut c = first;
        while (out.len() as u64) < n {
            if !self.valid(c) || out.len() as u64 > self.clusters {
                return Err(bad("exFAT cluster chain"));
            }
            out.push(c);
            c = if contiguous {
                c + 1
            } else {
                match self.next(c, read)? {
                    next if self.valid(next) => next,
                    _ => c + 1,
                }
            };
        }
        Ok(out)
    }

    /// A FAT-linked chain (the root directory), to its end.
    fn chain(&self, first: u64, read: &mut Reader) -> Result<Vec<u64>, String> {
        let mut out = Vec::new();
        let mut c = first;
        while self.valid(c) {
            if out.len() > 4096 {
                return Err(bad("exFAT directory size"));
            }
            out.push(c);
            c = self.next(c, read)?;
        }
        Ok(out)
    }

    fn read_clusters(&self, cs: &[u64], read: &mut Reader) -> Result<Vec<u8>, String> {
        let mut out = Vec::new();
        for &c in cs {
            out.extend(read(self.at(c), self.cluster as usize)?);
        }
        Ok(out)
    }
}

fn exfat_root(x: &Exfat, read: &mut Reader) -> Result<Vec<u8>, String> {
    let chain = x.chain(x.root, read)?;
    x.read_clusters(&chain, read)
}

fn exfat_used(start: &[u8], read: &mut Reader, r: &mut Ranges) -> Result<(), String> {
    let x = exfat_open(start, read)?;
    let root = exfat_root(&x, read)?;
    let entry = root
        .chunks_exact(32)
        .take_while(|e| e[0] != 0)
        .find(|e| e[0] == 0x81)
        .ok_or_else(|| bad("exFAT root directory"))?;
    let (first, len) = (u32le(entry, 20), u64le(entry, 24));
    if len < x.clusters.div_ceil(8) || len > 64 * 1024 * 1024 {
        return Err(bad("exFAT allocation bitmap"));
    }
    let cs = x.clusters_of(first, len.div_ceil(x.cluster), false, read)?;
    let bitmap = x.read_clusters(&cs, read)?;
    r.add(0, x.heap);
    r.bits(&bitmap, x.clusters, false, x.cluster, x.heap);
    Ok(())
}

/// File entries of an exFAT directory.
fn exfat_entries(data: &[u8]) -> Result<Vec<Entry>, String> {
    let entries: Vec<&[u8]> = data.chunks_exact(32).collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < entries.len() {
        let e = entries[i];
        match e[0] {
            0 => break,
            0x85 => {
                let secondary = e[1] as usize;
                let set = entries
                    .get(i + 1..i + 1 + secondary)
                    .ok_or_else(|| bad("exFAT directory"))?;
                let stream = set
                    .first()
                    .filter(|s| s[0] == 0xC0)
                    .ok_or_else(|| bad("exFAT directory"))?;
                let name_len = stream[3] as usize;
                let units: Vec<u16> = set[1..]
                    .iter()
                    .filter(|s| s[0] == 0xC1)
                    .flat_map(|s| {
                        s[2..32]
                            .chunks_exact(2)
                            .map(|c| u16::from_le_bytes([c[0], c[1]]))
                    })
                    .take(name_len)
                    .collect();
                // The location packs NoFatChain into bit 63.
                let contiguous = stream[1] & 2 != 0;
                out.push(Entry {
                    name: String::from_utf16_lossy(&units),
                    dir: u16le(e, 4) & 0x10 != 0,
                    location: u32le(stream, 20) | (u64::from(contiguous) << 63),
                    len: u64le(stream, 24),
                });
                i += 1 + secondary;
            }
            _ => i += 1,
        }
    }
    Ok(out)
}

fn exfat_has_files(start: &[u8], read: &mut Reader) -> Result<bool, String> {
    let x = exfat_open(start, read)?;
    let root = exfat_root(&x, read)?;
    let mut list = |e: &Entry| -> Result<Vec<Entry>, String> {
        if e.len > 64 * 1024 * 1024 {
            return Err(bad("exFAT directory size"));
        }
        let first = e.location & !(1 << 63);
        let contiguous = e.location >> 63 == 1;
        let cs = x.clusters_of(first, e.len.div_ceil(x.cluster).max(1), contiguous, read)?;
        let data = x.read_clusters(&cs, read)?;
        exfat_entries(&data[..(e.len as usize).min(data.len())])
    };
    dir_has_files(exfat_entries(&root)?, false, 0, &mut list)
}

// ---------------------------------------------------------------------
// HFS+

struct Hfs {
    bs: u64,
    total: u64,
}

/// The blocks of a fork (from its 8 extents in the volume header), or an
/// error if they don't cover `size` bytes (more extents are elsewhere).
fn hfs_fork(fork: &[u8], bs: u64) -> Result<(Vec<(u64, u64)>, u64), String> {
    let size = u64::from_be_bytes(fork[..8].try_into().unwrap());
    let mut ext = Vec::new();
    let mut have = 0;
    for i in 0..8 {
        let (s, n) = (u32be(fork, 16 + 8 * i), u32be(fork, 20 + 8 * i));
        if n == 0 {
            break;
        }
        ext.push((s, n));
        have += n * bs;
    }
    if have < size {
        return Err("HFS+ file with extents elsewhere".into());
    }
    Ok((ext, size))
}

fn hfs_open(start: &[u8]) -> Result<(Hfs, &[u8]), String> {
    let vh = start
        .get(1024..1536)
        .ok_or_else(|| bad("HFS+ volume header"))?;
    if !matches!(&vh[..2], b"H+" | b"HX") {
        return Err(bad("HFS+ volume header"));
    }
    let bs = u32be(vh, 40);
    if !bs.is_power_of_two() || !(512..=1 << 20).contains(&bs) {
        return Err(bad("HFS+ block size"));
    }
    Ok((
        Hfs {
            bs,
            total: u32be(vh, 44),
        },
        vh,
    ))
}

/// Reads `len` bytes at `at` of a fork's data.
fn hfs_read_fork(
    ext: &[(u64, u64)],
    bs: u64,
    mut at: u64,
    len: u64,
    read: &mut Reader,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(len as usize);
    for &(s, n) in ext {
        let bytes = n * bs;
        if at >= bytes {
            at -= bytes;
            continue;
        }
        let want = (bytes - at).min(len - out.len() as u64);
        out.extend(read(s * bs + at, want as usize)?);
        at = 0;
        if out.len() as u64 == len {
            return Ok(out);
        }
    }
    Err(bad("HFS+ fork size"))
}

fn hfs_used(start: &[u8], len: u64, read: &mut Reader, r: &mut Ranges) -> Result<(), String> {
    let (h, vh) = hfs_open(start)?;
    let (ext, size) = hfs_fork(&vh[112..192], h.bs)?;
    let need = h.total.div_ceil(8);
    if size < need || need > 512 * 1024 * 1024 {
        return Err(bad("HFS+ allocation file"));
    }
    let bitmap = hfs_read_fork(&ext, h.bs, 0, need, read)?;
    r.add(0, 1536);
    r.bits(&bitmap, h.total, true, h.bs, 0);
    // The alternate volume header: 1024 bytes before the end.
    let end = (h.total * h.bs).min(len);
    r.add(end.saturating_sub(1024), end);
    Ok(())
}

fn hfs_has_files(start: &[u8], read: &mut Reader) -> Result<bool, String> {
    let (h, vh) = hfs_open(start)?;
    let (ext, _) = hfs_fork(&vh[272..352], h.bs)?;
    let header = hfs_read_fork(&ext, h.bs, 0, 512, read)?;
    let node_size = u16be(&header, 32);
    let leaf_records = u32be(&header, 20);
    if !(512..=32768).contains(&node_size) {
        return Err(bad("HFS+ catalog"));
    }
    if leaf_records > 4096 {
        return Ok(true);
    }
    // cnid -> (parent, name, folder)
    let mut items: std::collections::HashMap<u64, (u64, String, bool)> = Default::default();
    let mut node = u32be(&header, 24);
    let mut seen = 0;
    while node != 0 {
        seen += 1;
        if seen > 4096 {
            return Ok(true);
        }
        let b = hfs_read_fork(&ext, h.bs, node * node_size, node_size, read)?;
        if b[8] as i8 != -1 {
            return Err(bad("HFS+ catalog leaf"));
        }
        let n = u16be(&b, 10) as usize;
        for i in 0..n {
            let at = node_size as usize - 2 * (i + 1);
            let off = u16be(&b, at) as usize;
            let rec = b.get(off..).ok_or_else(|| bad("HFS+ catalog record"))?;
            let key_len = u16be(rec, 0) as usize;
            let parent = u32be(rec, 2);
            let name_len = u16be(rec, 6) as usize;
            let units: Vec<u16> = rec
                .get(8..8 + 2 * name_len)
                .ok_or_else(|| bad("HFS+ catalog record"))?
                .chunks_exact(2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            let data = rec
                .get(2 + key_len..)
                .ok_or_else(|| bad("HFS+ catalog record"))?;
            let kind = u16be(data, 0);
            if kind == 1 || kind == 2 {
                let id = u32be(data, 8);
                items.insert(id, (parent, String::from_utf16_lossy(&units), kind == 1));
            }
        }
        node = u32be(&b, 0);
    }
    let private = |name: &str| {
        name == ".journal"
            || name == ".journal_info_block"
            || name == ".HFS+ Private Directory Data\r"
            || name.trim_start_matches('\0') == "HFS+ Private Data"
    };
    for (&id, (parent, name, folder)) in &items {
        if id <= 2 {
            continue;
        }
        let (mut p, mut nm) = (*parent, name);
        let (mut system, mut trash) = (name == ".DS_Store", false);
        let mut depth = 0;
        while !system {
            depth += 1;
            if depth > 64 {
                return Ok(true);
            }
            if p == 2 {
                system = system_name(nm) || private(nm);
                trash = trash_name(nm);
                break;
            }
            match items.get(&p) {
                Some((pp, pn, _)) => {
                    p = *pp;
                    nm = pn;
                }
                None => return Ok(true),
            }
        }
        if system || (trash && *folder) {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

#[cfg(test)]
#[path = "alloc_tests.rs"]
mod tests;
