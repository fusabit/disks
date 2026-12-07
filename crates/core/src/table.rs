//! Adding one entry to an existing GPT or MBR partition table. Pure: this
//! works on byte buffers that `disk-io` reads from and writes back to the
//! device; it never touches a disk itself.
//!
//! Used where `diskutil` can't add a partition: next to existing
//! partitions on an MBR disk, and in free space before the first partition
//! of a GPT disk. Everything that is not an empty slot is left exactly as
//! it was; both GPT copies (primary and backup) and their checksums are
//! updated together.

/// What a partition holds; decides its partition type.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    /// exFAT and NTFS: "basic data" (GPT), 0x07 (MBR).
    BasicData,
    Fat32,
    Apfs,
    HfsPlus,
    /// ext2/3/4: "Linux filesystem" (GPT), 0x83 (MBR).
    Linux,
}

impl EntryKind {
    pub fn arg(self) -> &'static str {
        match self {
            EntryKind::BasicData => "basic",
            EntryKind::Fat32 => "fat32",
            EntryKind::Apfs => "apfs",
            EntryKind::HfsPlus => "hfsplus",
            EntryKind::Linux => "linux",
        }
    }

    pub fn from_arg(s: &str) -> Option<EntryKind> {
        Some(match s {
            "basic" => EntryKind::BasicData,
            "fat32" => EntryKind::Fat32,
            "apfs" => EntryKind::Apfs,
            "hfsplus" => EntryKind::HfsPlus,
            "linux" => EntryKind::Linux,
            _ => return None,
        })
    }

    fn gpt_type(self) -> [u8; 16] {
        guid_le(match self {
            EntryKind::BasicData | EntryKind::Fat32 => "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7",
            EntryKind::Apfs => "7C3457EF-0000-11AA-AA11-00306543ECAC",
            EntryKind::HfsPlus => "48465300-0000-11AA-AA11-00306543ECAC",
            EntryKind::Linux => "0FC63DAF-8483-4772-8E79-3D69D8477DE4",
        })
        .expect("valid constant GUID")
    }

    fn mbr_type(self) -> Option<u8> {
        match self {
            EntryKind::BasicData => Some(0x07),
            EntryKind::Fat32 => Some(0x0C),
            EntryKind::HfsPlus => Some(0xAF),
            EntryKind::Linux => Some(0x83),
            // APFS needs GPT (macOS refuses it on MBR).
            EntryKind::Apfs => None,
        }
    }
}

/// A GUID in the mixed-endian byte order GPT stores on disk.
pub fn guid_le(text: &str) -> Option<[u8; 16]> {
    let hex: String = text.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return None;
    }
    let mut b = [0u8; 16];
    for (i, byte) in b.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    b[0..4].reverse();
    b[4..6].reverse();
    b[6..8].reverse();
    Some(b)
}

/// CRC-32 (IEEE 802.3), as used by GPT.
pub fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

// ------------------------------------------------------------------ MBR

const MBR_TABLE: usize = 446;

/// Adds a primary partition to the MBR in `sector0` (the first 512 bytes of
/// the disk). `start` and `sectors` are in units of `block` bytes; `disk_sectors`
/// is the disk size in blocks. Returns the new sector 0.
pub fn mbr_add(
    sector0: &[u8],
    disk_sectors: u64,
    start: u64,
    sectors: u64,
    kind: EntryKind,
) -> Result<Vec<u8>, String> {
    if sector0.len() < 512 || sector0[510] != 0x55 || sector0[511] != 0xAA {
        return Err("the disk has no valid MBR".into());
    }
    let type_byte = kind.mbr_type().ok_or("APFS needs a GPT partition table.")?;
    if sectors == 0 || start == 0 {
        return Err("invalid partition position".into());
    }
    let end = start.checked_add(sectors).ok_or("partition too large")?;
    if end > disk_sectors || end > u32::MAX as u64 + 1 {
        return Err("the partition does not fit on the disk (MBR is limited to 2 TiB)".into());
    }
    let mut free_slot = None;
    for i in 0..4 {
        let e = &sector0[MBR_TABLE + i * 16..MBR_TABLE + (i + 1) * 16];
        let ty = e[4];
        let s = u32_at(e, 8) as u64;
        let n = u32_at(e, 12) as u64;
        match ty {
            0 if n == 0 => {
                free_slot.get_or_insert(i);
                continue;
            }
            0xEE => return Err("this is a GPT disk (protective MBR)".into()),
            0x05 | 0x0F | 0x85 => {
                return Err("disks with extended (logical) partitions can't be changed yet".into())
            }
            _ => {}
        }
        if start < s + n && s < end {
            return Err("the new partition would overlap an existing one".into());
        }
    }
    let slot = free_slot.ok_or(
        "MBR disks can hold at most 4 partitions. Delete one first, or use a GPT partition table.",
    )?;
    let mut out = sector0.to_vec();
    let e = &mut out[MBR_TABLE + slot * 16..MBR_TABLE + (slot + 1) * 16];
    e[0] = 0x00; // not bootable
    e[1..4].copy_from_slice(&[0xFE, 0xFF, 0xFF]); // CHS unused: LBA only
    e[4] = type_byte;
    e[5..8].copy_from_slice(&[0xFE, 0xFF, 0xFF]);
    e[8..12].copy_from_slice(&(start as u32).to_le_bytes());
    e[12..16].copy_from_slice(&(sectors as u32).to_le_bytes());
    Ok(out)
}

/// Changes the entry that starts at block `start`: its size (the start
/// stays) and/or its type. Returns the new sector 0.
pub fn mbr_edit(
    sector0: &[u8],
    disk_sectors: u64,
    start: u64,
    new_sectors: Option<u64>,
    kind: Option<EntryKind>,
) -> Result<Vec<u8>, String> {
    mbr_change(sector0, disk_sectors, start, start, new_sectors, kind)
}

/// Moves the primary entry that starts at block `start` to `new_start`,
/// with `sectors` blocks (Move/Resize; the data is copied by the caller).
/// It must not overlap any other entry, the extended partition included.
pub fn mbr_move(
    sector0: &[u8],
    disk_sectors: u64,
    start: u64,
    new_start: u64,
    sectors: u64,
) -> Result<Vec<u8>, String> {
    mbr_change(sector0, disk_sectors, start, new_start, Some(sectors), None)
}

fn mbr_change(
    sector0: &[u8],
    disk_sectors: u64,
    start: u64,
    new_start: u64,
    new_sectors: Option<u64>,
    kind: Option<EntryKind>,
) -> Result<Vec<u8>, String> {
    if sector0.len() < 512 || sector0[510] != 0x55 || sector0[511] != 0xAA {
        return Err("the disk has no valid MBR".into());
    }
    let mut slot = None;
    let mut others = Vec::new();
    for i in 0..4 {
        let e = &sector0[MBR_TABLE + i * 16..MBR_TABLE + (i + 1) * 16];
        let (ty, s, n) = (e[4], u32_at(e, 8) as u64, u32_at(e, 12) as u64);
        if ty == 0 && n == 0 {
            continue;
        }
        if ty == 0xEE {
            return Err("this is a GPT disk (protective MBR)".into());
        }
        if s == start && slot.is_none() {
            slot = Some((i, n));
        } else {
            others.push((s, n));
        }
    }
    let (slot, current) = slot.ok_or("no partition starts at that position")?;
    let sectors = new_sectors.unwrap_or(current);
    if sectors == 0 {
        return Err("invalid partition size".into());
    }
    if new_start == 0 || new_start > u32::MAX as u64 {
        return Err("invalid partition position".into());
    }
    let start = new_start;
    let end = start + sectors;
    if end > disk_sectors || end > u32::MAX as u64 + 1 {
        return Err("the partition does not fit on the disk (MBR is limited to 2 TiB)".into());
    }
    if others.iter().any(|&(s, n)| start < s + n && s < end) {
        return Err("the partition would overlap another one".into());
    }
    let mut out = sector0.to_vec();
    let e = &mut out[MBR_TABLE + slot * 16..MBR_TABLE + (slot + 1) * 16];
    if let Some(k) = kind {
        e[4] = k.mbr_type().ok_or("APFS needs a GPT partition table.")?;
    }
    e[8..12].copy_from_slice(&(start as u32).to_le_bytes());
    e[12..16].copy_from_slice(&(sectors as u32).to_le_bytes());
    Ok(out)
}

// ------------------------------------------------- MBR logical partitions

/// The extended partition in sector 0, if there is one: (slot, first
/// block, blocks).
pub fn mbr_extended(sector0: &[u8]) -> Option<(usize, u64, u64)> {
    if sector0.len() < 512 {
        return None;
    }
    (0..4).find_map(|i| {
        let e = &sector0[MBR_TABLE + i * 16..MBR_TABLE + (i + 1) * 16];
        matches!(e[4], 0x05 | 0x0F | 0x85).then(|| (i, u32_at(e, 8) as u64, u32_at(e, 12) as u64))
    })
}

/// Whether a primary entry of sector 0 starts at block `start`.
pub fn mbr_primary_at(sector0: &[u8], start: u64) -> bool {
    sector0.len() >= 512
        && (0..4).any(|i| {
            let e = &sector0[MBR_TABLE + i * 16..MBR_TABLE + (i + 1) * 16];
            e[4] != 0 && !matches!(e[4], 0x05 | 0x0F | 0x85) && u32_at(e, 8) as u64 == start
        })
}

/// One extended boot record of the chain: where it is and its first 512
/// bytes. Entry 0 is the logical partition (start relative to this EBR),
/// entry 1 links to the next EBR (start relative to the extended
/// partition; size from that EBR to the end of its logical partition).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ebr {
    pub lba: u64,
    pub sector: Vec<u8>,
}

/// Most logical partitions we follow (a loop in a broken chain ends here).
const MAX_LOGICAL: usize = 128;

/// Reads the chain of EBRs of the extended partition at `ext_start`
/// (`read` returns the 512 bytes at a block). Refuses broken chains.
pub fn ebr_chain(
    ext_start: u64,
    ext_sectors: u64,
    read: &mut dyn FnMut(u64) -> Result<Vec<u8>, String>,
) -> Result<Vec<Ebr>, String> {
    let ext_end = ext_start + ext_sectors;
    let mut chain = Vec::new();
    let mut lba = ext_start;
    loop {
        if chain.len() >= MAX_LOGICAL {
            return Err("the chain of logical partitions is too long or loops".into());
        }
        if lba < ext_start || lba >= ext_end {
            return Err("a logical partition record is outside the extended partition".into());
        }
        let sector = read(lba)?;
        if sector.len() < 512 || sector[510] != 0x55 || sector[511] != 0xAA {
            return Err(format!("no valid logical partition record at block {lba}"));
        }
        let link = &sector[MBR_TABLE + 16..MBR_TABLE + 32];
        let (link_type, next) = (link[4], u32_at(link, 8) as u64);
        chain.push(Ebr { lba, sector });
        if link_type == 0 || next == 0 {
            return Ok(chain);
        }
        lba = ext_start + next;
    }
}

/// Changes the logical partition that starts at block `start`: its size
/// (the start stays) and/or its type. Returns the blocks to write, in a
/// safe order: when it grows past the end of the extended partition, the
/// extended entry in sector 0 (block 0) first; then its own EBR; then the
/// link to it in the EBR before.
pub fn mbr_edit_logical(
    sector0: &[u8],
    chain: &[Ebr],
    disk_sectors: u64,
    start: u64,
    new_sectors: Option<u64>,
    kind: Option<EntryKind>,
) -> Result<Vec<(u64, Vec<u8>)>, String> {
    if sector0.len() < 512 || sector0[510] != 0x55 || sector0[511] != 0xAA {
        return Err("the disk has no valid MBR".into());
    }
    let (ext_slot, ext_start, ext_sectors) =
        mbr_extended(sector0).ok_or("no partition starts at that position")?;
    let entry = |e: &Ebr, i: usize| {
        let x = &e.sector[MBR_TABLE + i * 16..MBR_TABLE + (i + 1) * 16];
        (x[4], u32_at(x, 8) as u64, u32_at(x, 12) as u64)
    };
    let k = chain
        .iter()
        .position(|e| {
            let (ty, rel, n) = entry(e, 0);
            ty != 0 && n != 0 && e.lba + rel == start
        })
        .ok_or("no partition starts at that position")?;
    let current = entry(&chain[k], 0).2;
    let sectors = new_sectors.unwrap_or(current);
    if sectors == 0 {
        return Err("invalid partition size".into());
    }
    let end = start + sectors;
    if end > disk_sectors || end > u32::MAX as u64 + 1 {
        return Err("the partition does not fit on the disk (MBR is limited to 2 TiB)".into());
    }
    let mut writes = Vec::new();
    match chain.get(k + 1) {
        // The next logical partition's record comes right after.
        Some(next) if end > next.lba => {
            return Err("the partition would overlap another one".into())
        }
        Some(_) => {}
        // The last one may grow past the extended partition, which then
        // grows with it, if no primary partition is in the way.
        None if end > ext_start + ext_sectors => {
            let overlaps = (0..4).filter(|&i| i != ext_slot).any(|i| {
                let e = &sector0[MBR_TABLE + i * 16..MBR_TABLE + (i + 1) * 16];
                let (s, n) = (u32_at(e, 8) as u64, u32_at(e, 12) as u64);
                e[4] != 0 && n != 0 && ext_start < s + n && s < end
            });
            if overlaps {
                return Err("the partition would overlap another one".into());
            }
            let mut s0 = sector0[..512].to_vec();
            let e = &mut s0[MBR_TABLE + ext_slot * 16..MBR_TABLE + (ext_slot + 1) * 16];
            e[12..16].copy_from_slice(&((end - ext_start) as u32).to_le_bytes());
            writes.push((0, s0));
        }
        None => {}
    }
    let mut own = chain[k].sector[..512].to_vec();
    {
        let e = &mut own[MBR_TABLE..MBR_TABLE + 16];
        if let Some(kind) = kind {
            e[4] = kind.mbr_type().ok_or("APFS needs a GPT partition table.")?;
        }
        e[12..16].copy_from_slice(&(sectors as u32).to_le_bytes());
    }
    writes.push((chain[k].lba, own));
    if k > 0 {
        let mut prev = chain[k - 1].sector[..512].to_vec();
        let e = &mut prev[MBR_TABLE + 16..MBR_TABLE + 32];
        e[12..16].copy_from_slice(&((end - chain[k].lba) as u32).to_le_bytes());
        writes.push((chain[k - 1].lba, prev));
    }
    Ok(writes)
}

// ------------------------------------------------------------------ GPT

/// Where the GPT lives on a disk, read from the primary header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GptLocation {
    pub entries_lba: u64,
    /// Bytes of the entry array, rounded up to whole blocks.
    pub entries_len: u64,
    pub backup_lba: u64,
}

/// Validates the primary header (LBA 1) and says where the rest is.
pub fn gpt_locate(primary_header: &[u8], block: u64) -> Result<GptLocation, String> {
    let h = primary_header;
    if h.len() < 92 || &h[0..8] != b"EFI PART" {
        return Err("the disk has no valid GPT header".into());
    }
    let size = u32_at(h, 12) as usize;
    if !(92..=h.len()).contains(&size) {
        return Err("unexpected GPT header size".into());
    }
    let mut copy = h[..size].to_vec();
    copy[16..20].fill(0);
    if crc32(&copy) != u32_at(h, 16) {
        return Err("the GPT header checksum is wrong; repair the disk first".into());
    }
    let count = u32_at(h, 80) as u64;
    let esize = u32_at(h, 84) as u64;
    if esize < 128 || count == 0 || count * esize > 1 << 20 {
        return Err("unexpected GPT entry array".into());
    }
    let bytes = count * esize;
    Ok(GptLocation {
        entries_lba: u64_at(h, 72),
        entries_len: bytes.div_ceil(block) * block,
        backup_lba: u64_at(h, 32),
    })
}

/// The buffers to write back after adding a GPT entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GptUpdate {
    pub primary_header: Vec<u8>,
    pub entries: Vec<u8>,
    pub entries_lba: u64,
    pub backup_header: Vec<u8>,
    pub backup_lba: u64,
    pub backup_entries_lba: u64,
}

/// Adds an entry covering blocks `first..=last`. `unique` is the new
/// partition's unique GUID (random, from the caller).
#[allow(clippy::too_many_arguments)]
pub fn gpt_add(
    primary_header: &[u8],
    entries: &[u8],
    backup_header: &[u8],
    first: u64,
    last: u64,
    kind: EntryKind,
    unique: [u8; 16],
    name: &str,
) -> Result<GptUpdate, String> {
    let h = primary_header;
    let size = u32_at(h, 12) as usize;
    let count = u32_at(h, 80) as usize;
    let esize = u32_at(h, 84) as usize;
    let used = count * esize;
    if entries.len() < used {
        return Err("short GPT entry array".into());
    }
    if crc32(&entries[..used]) != u32_at(h, 88) {
        return Err("the GPT entry checksum is wrong; repair the disk first".into());
    }
    if backup_header.len() < size || &backup_header[0..8] != b"EFI PART" {
        return Err("the backup GPT header is missing; repair the disk first".into());
    }
    let (first_usable, last_usable) = (u64_at(h, 40), u64_at(h, 48));
    if first > last || first < first_usable || last > last_usable {
        return Err("the new partition is outside the usable area of the disk".into());
    }
    let mut slot = None;
    for i in 0..count {
        let e = &entries[i * esize..(i + 1) * esize];
        if e[0..16].iter().all(|&b| b == 0) {
            slot.get_or_insert(i);
            continue;
        }
        let (s, l) = (u64_at(e, 32), u64_at(e, 40));
        if first <= l && s <= last {
            return Err("the new partition would overlap an existing one".into());
        }
    }
    let slot = slot.ok_or("the GPT has no free entry left")?;

    let mut new_entries = entries.to_vec();
    let e = &mut new_entries[slot * esize..(slot + 1) * esize];
    e.fill(0);
    e[0..16].copy_from_slice(&kind.gpt_type());
    e[16..32].copy_from_slice(&unique);
    e[32..40].copy_from_slice(&first.to_le_bytes());
    e[40..48].copy_from_slice(&last.to_le_bytes());
    for (i, unit) in name.encode_utf16().take(36).enumerate() {
        e[56 + i * 2..58 + i * 2].copy_from_slice(&unit.to_le_bytes());
    }
    let entries_crc = crc32(&new_entries[..used]);

    let finish = |hdr: &[u8]| -> Vec<u8> {
        let mut out = hdr.to_vec();
        out[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        out[16..20].fill(0);
        let crc = crc32(&out[..size]);
        out[16..20].copy_from_slice(&crc.to_le_bytes());
        out
    };
    Ok(GptUpdate {
        primary_header: finish(h),
        entries: new_entries,
        entries_lba: u64_at(h, 72),
        backup_header: finish(backup_header),
        backup_lba: u64_at(h, 32),
        backup_entries_lba: u64_at(backup_header, 72),
    })
}

/// Changes the entry whose first block is `first`: its last block (the
/// start stays) and/or its type. Both copies and checksums are updated.
pub fn gpt_edit(
    primary_header: &[u8],
    entries: &[u8],
    backup_header: &[u8],
    first: u64,
    new_last: Option<u64>,
    kind: Option<EntryKind>,
) -> Result<GptUpdate, String> {
    gpt_change(
        primary_header,
        entries,
        backup_header,
        first,
        first,
        new_last,
        kind,
    )
}

/// Moves the entry whose first block is `first` to `new_first..=new_last`
/// (Move/Resize; the data is copied by the caller). Type, GUIDs, name and
/// attributes stay; both copies and checksums are updated.
pub fn gpt_move(
    primary_header: &[u8],
    entries: &[u8],
    backup_header: &[u8],
    first: u64,
    new_first: u64,
    new_last: u64,
) -> Result<GptUpdate, String> {
    gpt_change(
        primary_header,
        entries,
        backup_header,
        first,
        new_first,
        Some(new_last),
        None,
    )
}

fn gpt_change(
    primary_header: &[u8],
    entries: &[u8],
    backup_header: &[u8],
    first: u64,
    new_first: u64,
    new_last: Option<u64>,
    kind: Option<EntryKind>,
) -> Result<GptUpdate, String> {
    let h = primary_header;
    let size = u32_at(h, 12) as usize;
    let count = u32_at(h, 80) as usize;
    let esize = u32_at(h, 84) as usize;
    let used = count * esize;
    if entries.len() < used {
        return Err("short GPT entry array".into());
    }
    if crc32(&entries[..used]) != u32_at(h, 88) {
        return Err("the GPT entry checksum is wrong; repair the disk first".into());
    }
    if backup_header.len() < size || &backup_header[0..8] != b"EFI PART" {
        return Err("the backup GPT header is missing; repair the disk first".into());
    }
    let mut slot = None;
    let mut others = Vec::new();
    for i in 0..count {
        let e = &entries[i * esize..(i + 1) * esize];
        if e[0..16].iter().all(|&b| b == 0) {
            continue;
        }
        let (s, l) = (u64_at(e, 32), u64_at(e, 40));
        if s == first && slot.is_none() {
            slot = Some((i, l));
        } else {
            others.push((s, l));
        }
    }
    let (slot, current_last) = slot.ok_or("no partition starts at that position")?;
    let last = new_last.unwrap_or(current_last);
    let first = new_first;
    if first < u64_at(h, 40) {
        return Err("the partition would start outside the usable area of the disk".into());
    }
    if last < first || last > u64_at(h, 48) {
        return Err("the partition would end outside the usable area of the disk".into());
    }
    if others.iter().any(|&(s, l)| first <= l && s <= last) {
        return Err("the partition would overlap another one".into());
    }
    let mut new_entries = entries.to_vec();
    let e = &mut new_entries[slot * esize..(slot + 1) * esize];
    if let Some(k) = kind {
        e[0..16].copy_from_slice(&k.gpt_type());
    }
    e[32..40].copy_from_slice(&first.to_le_bytes());
    e[40..48].copy_from_slice(&last.to_le_bytes());
    let entries_crc = crc32(&new_entries[..used]);
    let finish = |hdr: &[u8]| -> Vec<u8> {
        let mut out = hdr.to_vec();
        out[88..92].copy_from_slice(&entries_crc.to_le_bytes());
        out[16..20].fill(0);
        let crc = crc32(&out[..size]);
        out[16..20].copy_from_slice(&crc.to_le_bytes());
        out
    };
    Ok(GptUpdate {
        primary_header: finish(h),
        entries: new_entries,
        entries_lba: u64_at(h, 72),
        backup_header: finish(backup_header),
        backup_lba: u64_at(h, 32),
        backup_entries_lba: u64_at(backup_header, 72),
    })
}

#[cfg(test)]
#[path = "table_tests.rs"]
mod tests;
