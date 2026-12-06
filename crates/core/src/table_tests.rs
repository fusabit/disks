use super::*;

const B: u64 = 512;

#[test]
fn crc32_matches_the_standard_check_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    assert_eq!(crc32(b""), 0);
}

#[test]
fn guids_use_the_gpt_byte_order() {
    let g = guid_le("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7").unwrap();
    assert_eq!(
        g,
        [
            0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26,
            0x99, 0xC7
        ]
    );
    assert!(guid_le("not a guid").is_none());
}

// ---------------------------------------------------------------- MBR

fn mbr(entries: &[(u8, u32, u32)]) -> Vec<u8> {
    let mut s = vec![0u8; 512];
    s[510] = 0x55;
    s[511] = 0xAA;
    for (i, (ty, start, n)) in entries.iter().enumerate() {
        let e = &mut s[446 + i * 16..446 + (i + 1) * 16];
        e[4] = *ty;
        e[8..12].copy_from_slice(&start.to_le_bytes());
        e[12..16].copy_from_slice(&n.to_le_bytes());
    }
    s
}

fn mbr_entry(s: &[u8], i: usize) -> (u8, u32, u32) {
    let e = &s[446 + i * 16..446 + (i + 1) * 16];
    (e[4], u32_at(e, 8), u32_at(e, 12))
}

#[test]
fn mbr_adds_a_partition_next_to_an_existing_one() {
    let before = mbr(&[(0x0C, 2048, 600_000)]);
    let after = mbr_add(&before, 4_194_304, 602_112, 400_000, EntryKind::BasicData).unwrap();
    assert_eq!(
        mbr_entry(&after, 0),
        (0x0C, 2048, 600_000),
        "existing entry kept"
    );
    assert_eq!(mbr_entry(&after, 1), (0x07, 602_112, 400_000));
    // Everything outside the new entry is unchanged (boot code, signature).
    assert_eq!(after[..462], before[..462]);
    assert_eq!(after[478..], before[478..]);
}

#[test]
fn mbr_uses_the_right_type_per_file_system() {
    let before = mbr(&[]);
    let t = |k| mbr_entry(&mbr_add(&before, 1 << 22, 2048, 4096, k).unwrap(), 0).0;
    assert_eq!(t(EntryKind::Fat32), 0x0C);
    assert_eq!(t(EntryKind::BasicData), 0x07);
    assert_eq!(t(EntryKind::HfsPlus), 0xAF);
    assert!(mbr_add(&before, 1 << 22, 2048, 4096, EntryKind::Apfs)
        .unwrap_err()
        .contains("GPT"));
}

#[test]
fn mbr_refuses_a_fifth_partition() {
    let full = mbr(&[
        (7, 2048, 100),
        (7, 4096, 100),
        (7, 8192, 100),
        (7, 16384, 100),
    ]);
    let err = mbr_add(&full, 1 << 22, 32768, 100, EntryKind::BasicData).unwrap_err();
    assert!(err.contains("at most 4 partitions"), "{err}");
}

#[test]
fn mbr_refuses_overlaps_and_out_of_range() {
    let before = mbr(&[(0x0C, 2048, 10_000)]);
    assert!(mbr_add(&before, 1 << 22, 5000, 100, EntryKind::BasicData)
        .unwrap_err()
        .contains("overlap"));
    assert!(
        mbr_add(&before, 20_000, 15_000, 10_000, EntryKind::BasicData)
            .unwrap_err()
            .contains("does not fit")
    );
}

#[test]
fn mbr_refuses_gpt_extended_and_invalid_sectors() {
    let protective = mbr(&[(0xEE, 1, 0xFFFF_FFFF)]);
    assert!(
        mbr_add(&protective, 1 << 22, 2048, 100, EntryKind::BasicData)
            .unwrap_err()
            .contains("GPT")
    );
    let extended = mbr(&[(0x0F, 2048, 100_000)]);
    assert!(
        mbr_add(&extended, 1 << 22, 200_000, 100, EntryKind::BasicData)
            .unwrap_err()
            .contains("extended")
    );
    let mut blank = mbr(&[]);
    blank[511] = 0;
    assert!(mbr_add(&blank, 1 << 22, 2048, 100, EntryKind::BasicData).is_err());
}

// ---------------------------------------------------------------- GPT

struct Gpt {
    primary: Vec<u8>,
    entries: Vec<u8>,
    backup: Vec<u8>,
}

/// A valid GPT for a disk of `sectors` blocks with the given entries
/// (first, last).
fn gpt(sectors: u64, parts: &[(u64, u64)]) -> Gpt {
    let mut entries = vec![0u8; 128 * 128];
    for (i, (first, last)) in parts.iter().enumerate() {
        let e = &mut entries[i * 128..(i + 1) * 128];
        e[0..16].copy_from_slice(&EntryKind::BasicData.gpt_type());
        e[16] = i as u8 + 1;
        e[32..40].copy_from_slice(&first.to_le_bytes());
        e[40..48].copy_from_slice(&last.to_le_bytes());
    }
    let header = |my: u64, alt: u64, entries_lba: u64| {
        let mut h = vec![0u8; B as usize];
        h[0..8].copy_from_slice(b"EFI PART");
        h[8..12].copy_from_slice(&0x0001_0000u32.to_le_bytes());
        h[12..16].copy_from_slice(&92u32.to_le_bytes());
        h[24..32].copy_from_slice(&my.to_le_bytes());
        h[32..40].copy_from_slice(&alt.to_le_bytes());
        h[40..48].copy_from_slice(&34u64.to_le_bytes());
        h[48..56].copy_from_slice(&(sectors - 34).to_le_bytes());
        h[72..80].copy_from_slice(&entries_lba.to_le_bytes());
        h[80..84].copy_from_slice(&128u32.to_le_bytes());
        h[84..88].copy_from_slice(&128u32.to_le_bytes());
        h[88..92].copy_from_slice(&crc32(&entries).to_le_bytes());
        let crc = crc32(&h[..92]);
        h[16..20].copy_from_slice(&crc.to_le_bytes());
        h
    };
    Gpt {
        primary: header(1, sectors - 1, 2),
        backup: header(sectors - 1, 1, sectors - 33),
        entries: entries.clone(),
    }
}

fn header_ok(h: &[u8], entries: &[u8]) -> bool {
    let mut c = h[..92].to_vec();
    c[16..20].fill(0);
    crc32(&c) == u32_at(h, 16) && crc32(entries) == u32_at(h, 88)
}

const DISK: u64 = 4_194_304; // 2 GiB in 512-byte blocks

#[test]
fn gpt_locates_the_entry_array_and_backup() {
    let g = gpt(DISK, &[]);
    let loc = gpt_locate(&g.primary, B).unwrap();
    assert_eq!(loc.entries_lba, 2);
    assert_eq!(loc.entries_len, 128 * 128);
    assert_eq!(loc.backup_lba, DISK - 1);
}

#[test]
fn gpt_refuses_a_corrupt_header() {
    let mut g = gpt(DISK, &[]);
    g.primary[40] ^= 1;
    assert!(gpt_locate(&g.primary, B).unwrap_err().contains("checksum"));
    assert!(gpt_locate(&[0u8; 512], B).is_err());
}

#[test]
fn gpt_adds_an_entry_before_the_first_partition() {
    // Existing partition starts at 400 MiB; the new one goes at 1 MiB.
    let g = gpt(DISK, &[(819_200, 1_228_799)]);
    let unique = [7u8; 16];
    let up = gpt_add(
        &g.primary,
        &g.entries,
        &g.backup,
        2048,
        409_599,
        EntryKind::Apfs,
        unique,
        "NEW",
    )
    .unwrap();

    // Existing entry untouched, new one in the first free slot.
    assert_eq!(up.entries[..128], g.entries[..128]);
    let e = &up.entries[128..256];
    assert_eq!(e[0..16], EntryKind::Apfs.gpt_type());
    assert_eq!(e[16..32], unique);
    assert_eq!(u64_at(e, 32), 2048);
    assert_eq!(u64_at(e, 40), 409_599);
    assert_eq!(&e[56..62], &[b'N', 0, b'E', 0, b'W', 0]);

    // Both copies updated with valid checksums, at the right places.
    assert!(header_ok(&up.primary_header, &up.entries));
    assert!(header_ok(&up.backup_header, &up.entries));
    assert_eq!(up.entries_lba, 2);
    assert_eq!(up.backup_lba, DISK - 1);
    assert_eq!(up.backup_entries_lba, DISK - 33);
    // Only the checksums changed in the headers.
    assert_eq!(up.primary_header[20..88], g.primary[20..88]);
    assert_eq!(up.backup_header[20..88], g.backup[20..88]);
}

#[test]
fn gpt_refuses_overlaps_and_the_reserved_area() {
    let g = gpt(DISK, &[(2048, 409_599)]);
    let add = |first, last| {
        gpt_add(
            &g.primary,
            &g.entries,
            &g.backup,
            first,
            last,
            EntryKind::BasicData,
            [1; 16],
            "X",
        )
    };
    assert!(add(400_000, 500_000).unwrap_err().contains("overlap"));
    assert!(add(10, 1000).unwrap_err().contains("usable"));
    assert!(add(DISK - 40, DISK - 2).unwrap_err().contains("usable"));
    assert!(add(500_000, 400_000).is_err());
    assert!(add(409_600, 819_199).is_ok());
}

#[test]
fn gpt_refuses_a_corrupt_entry_array() {
    let mut g = gpt(DISK, &[(2048, 409_599)]);
    g.entries[40] ^= 1;
    let err = gpt_add(
        &g.primary,
        &g.entries,
        &g.backup,
        409_600,
        500_000,
        EntryKind::BasicData,
        [1; 16],
        "X",
    )
    .unwrap_err();
    assert!(err.contains("checksum"), "{err}");
}

#[test]
fn entry_kinds_round_trip_as_arguments() {
    for k in [
        EntryKind::BasicData,
        EntryKind::Fat32,
        EntryKind::Apfs,
        EntryKind::HfsPlus,
    ] {
        assert_eq!(EntryKind::from_arg(k.arg()), Some(k));
    }
    assert_eq!(EntryKind::from_arg("ntfs?"), None);
}

// ---------------------------------------------------------------- edits

#[test]
fn mbr_edit_changes_type_and_size_in_place() {
    let before = mbr(&[(0x0C, 2048, 600_000), (0x07, 602_112, 400_000)]);
    let typed = mbr_edit(&before, DISK, 602_112, None, Some(EntryKind::Linux)).unwrap();
    assert_eq!(mbr_entry(&typed, 1), (0x83, 602_112, 400_000));
    assert_eq!(mbr_entry(&typed, 0), (0x0C, 2048, 600_000));
    let grown = mbr_edit(&before, DISK, 602_112, Some(900_000), None).unwrap();
    assert_eq!(mbr_entry(&grown, 1), (0x07, 602_112, 900_000));
    // Only the size field changed.
    assert_eq!(grown[..474], before[..474]);
    assert_eq!(grown[478..], before[478..]);
}

#[test]
fn mbr_edit_refuses_overlaps_and_unknown_starts() {
    let before = mbr(&[(0x0C, 2048, 600_000), (0x07, 602_112, 400_000)]);
    assert!(mbr_edit(&before, DISK, 2048, Some(700_000), None)
        .unwrap_err()
        .contains("overlap"));
    assert!(mbr_edit(&before, DISK, 4096, None, Some(EntryKind::Linux))
        .unwrap_err()
        .contains("no partition"));
    assert!(mbr_edit(&before, 1_000_000, 602_112, Some(500_000), None)
        .unwrap_err()
        .contains("does not fit"));
    assert!(mbr_edit(&before, DISK, 2048, None, Some(EntryKind::Apfs)).is_err());
}

#[test]
fn gpt_edit_changes_type_and_end_in_both_copies() {
    let g = gpt(DISK, &[(2048, 409_599), (409_600, 819_199)]);
    let up = gpt_edit(
        &g.primary,
        &g.entries,
        &g.backup,
        409_600,
        Some(1_228_799),
        Some(EntryKind::Linux),
    )
    .unwrap();
    let e = &up.entries[128..256];
    assert_eq!(e[0..16], EntryKind::Linux.gpt_type());
    assert_eq!(u64_at(e, 32), 409_600, "start unchanged");
    assert_eq!(u64_at(e, 40), 1_228_799);
    assert_eq!(e[16..32], g.entries[128 + 16..128 + 32], "unique GUID kept");
    assert_eq!(up.entries[..128], g.entries[..128], "other entry untouched");
    assert!(header_ok(&up.primary_header, &up.entries));
    assert!(header_ok(&up.backup_header, &up.entries));
}

#[test]
fn gpt_edit_refuses_overlaps_and_the_reserved_area() {
    let g = gpt(DISK, &[(2048, 409_599), (409_600, 819_199)]);
    let edit = |first, last| gpt_edit(&g.primary, &g.entries, &g.backup, first, Some(last), None);
    assert!(edit(2048, 500_000).unwrap_err().contains("overlap"));
    assert!(edit(409_600, DISK - 2).unwrap_err().contains("usable"));
    assert!(edit(409_600, 409_599).is_err());
    assert!(edit(12_345, 500_000).unwrap_err().contains("no partition"));
    assert!(edit(409_600, 300_000).is_err());
    assert!(edit(2048, 300_000).is_ok(), "shrinking is fine");
}
