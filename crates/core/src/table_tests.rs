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
    assert_eq!(t(EntryKind::Fat16), 0x0E);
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
        EntryKind::Fat16,
        EntryKind::Apfs,
        EntryKind::HfsPlus,
        EntryKind::Linux,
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

// ------------------------------------------------- MBR logical partitions

/// An EBR: entry 0 the logical partition (start relative to the EBR),
/// entry 1 the link (start relative to the extended partition).
fn ebr(lba: u64, logical: (u8, u32, u32), link: (u8, u32, u32)) -> Ebr {
    Ebr {
        lba,
        sector: mbr(&[logical, link]),
    }
}

/// What hdiutil makes for the MBR test image: three primaries, then an
/// extended partition holding one logical NTFS partition, free space after.
fn with_logical() -> (Vec<u8>, Vec<Ebr>) {
    let s0 = mbr(&[
        (0x0B, 2048, 781_256),
        (0x07, 784_384, 781_256),
        (0x83, 1_566_720, 585_944),
        (0x05, 2_152_664, 587_776),
    ]);
    // The logical partition starts 1832 blocks after its EBR.
    (s0, vec![ebr(2_152_664, (0x07, 1832, 585_944), (0, 0, 0))])
}

#[test]
fn reads_the_chain_of_logical_partitions() {
    let (s0, chain) = with_logical();
    assert_eq!(mbr_extended(&s0), Some((3, 2_152_664, 587_776)));
    assert!(mbr_primary_at(&s0, 1_566_720));
    assert!(
        !mbr_primary_at(&s0, 2_152_664),
        "the extended entry is no partition"
    );
    let mut read = |lba: u64| {
        assert_eq!(lba, 2_152_664);
        Ok(chain[0].sector.clone())
    };
    assert_eq!(ebr_chain(2_152_664, 587_776, &mut read).unwrap(), chain);

    // A link to 0 ends the chain; a record that links to itself loops.
    let a = ebr(2_152_664, (0x07, 63, 100), (0x05, 200, 300));
    let b = ebr(2_152_864, (0x07, 63, 100), (0x05, 200, 300));
    let mut read = |lba: u64| {
        Ok(if lba == 2_152_664 {
            a.sector.clone()
        } else {
            b.sector.clone()
        })
    };
    assert!(ebr_chain(2_152_664, 587_776, &mut read)
        .unwrap_err()
        .contains("loops"));
    let mut read = |_| Ok(vec![0u8; 512]);
    assert!(ebr_chain(2_152_664, 587_776, &mut read).is_err());
}

#[test]
fn shrinks_and_grows_a_logical_partition() {
    let (s0, chain) = with_logical();
    let start = 2_152_664 + 1832;
    // Shrink: only its own record changes.
    let w = mbr_edit_logical(&s0, &chain, DISK, start, Some(409_600), None).unwrap();
    assert_eq!(w.len(), 1);
    assert_eq!(w[0].0, 2_152_664);
    assert_eq!(mbr_entry(&w[0].1, 0), (0x07, 1832, 409_600));
    assert_eq!(
        w[0].1[..458],
        chain[0].sector[..458],
        "only the size changed"
    );

    // Grow past the extended partition: sector 0 first, the extended
    // entry grows with it.
    let w = mbr_edit_logical(&s0, &chain, DISK, start, Some(1_000_000), None).unwrap();
    assert_eq!(w.iter().map(|x| x.0).collect::<Vec<_>>(), [0, 2_152_664]);
    assert_eq!(mbr_entry(&w[0].1, 3), (0x05, 2_152_664, 1_001_832));
    assert_eq!(mbr_entry(&w[0].1, 2), mbr_entry(&s0, 2));
    assert_eq!(mbr_entry(&w[1].1, 0), (0x07, 1832, 1_000_000));

    // Type change only.
    let w = mbr_edit_logical(&s0, &chain, DISK, start, None, Some(EntryKind::Linux)).unwrap();
    assert_eq!(mbr_entry(&w[0].1, 0), (0x83, 1832, 585_944));

    assert!(
        mbr_edit_logical(&s0, &chain, DISK, start + 1, Some(10), None)
            .unwrap_err()
            .contains("no partition")
    );
    assert!(
        mbr_edit_logical(&s0, &chain, 3_000_000, start, Some(1_000_000), None)
            .unwrap_err()
            .contains("does not fit")
    );
}

#[test]
fn a_logical_partition_keeps_clear_of_the_next_one_and_of_primaries() {
    // Two logical partitions; the first can't grow into the second's record.
    let s0 = mbr(&[
        (0x0B, 2048, 100_000),
        (0x05, 200_000, 400_000),
        (0x07, 700_000, 100_000),
    ]);
    let chain = vec![
        ebr(200_000, (0x07, 2048, 100_000), (0x05, 150_000, 152_048)),
        ebr(350_000, (0x83, 2048, 150_000), (0, 0, 0)),
    ];
    assert!(
        mbr_edit_logical(&s0, &chain, DISK, 202_048, Some(148_000), None)
            .unwrap_err()
            .contains("overlap")
    );
    assert!(mbr_edit_logical(&s0, &chain, DISK, 202_048, Some(147_952), None).is_ok());
    // The last one grows past the extended partition only up to the primary
    // after it.
    assert!(
        mbr_edit_logical(&s0, &chain, DISK, 352_048, Some(400_000), None)
            .unwrap_err()
            .contains("overlap")
    );
    // Shrinking the second updates the link in the first record too.
    let w = mbr_edit_logical(&s0, &chain, DISK, 352_048, Some(50_000), None).unwrap();
    assert_eq!(
        w.iter().map(|x| x.0).collect::<Vec<_>>(),
        [350_000, 200_000]
    );
    assert_eq!(mbr_entry(&w[0].1, 0), (0x83, 2048, 50_000));
    assert_eq!(mbr_entry(&w[1].1, 1), (0x05, 150_000, 52_048));
    assert_eq!(mbr_entry(&w[1].1, 0), (0x07, 2048, 100_000));
}

// ---------------------------------------------------------------- moves

#[test]
fn mbr_move_changes_start_and_size_only() {
    let before = mbr(&[(0x0C, 2048, 600_000), (0x07, 1_000_000, 400_000)]);
    // Left into the free space after the first partition.
    let moved = mbr_move(&before, DISK, 1_000_000, 604_160, 400_000).unwrap();
    assert_eq!(mbr_entry(&moved, 1), (0x07, 604_160, 400_000));
    assert_eq!(mbr_entry(&moved, 0), (0x0C, 2048, 600_000));
    assert_eq!(moved[..470], before[..470], "only the start and size");
    assert_eq!(moved[478..], before[478..]);
    // Never onto another partition, the extended one included.
    assert!(mbr_move(&before, DISK, 1_000_000, 500_000, 400_000)
        .unwrap_err()
        .contains("overlap"));
    let ext = mbr(&[
        (0x0C, 2048, 600_000),
        (0x07, 1_000_000, 400_000),
        (0x05, 1_500_000, 100_000),
    ]);
    assert!(mbr_move(&ext, DISK, 1_000_000, 1_200_000, 400_000)
        .unwrap_err()
        .contains("overlap"));
    assert!(mbr_move(&before, DISK, 1_000_000, 0, 400_000).is_err());
    assert!(mbr_move(&before, DISK, 4096, 604_160, 400_000)
        .unwrap_err()
        .contains("no partition"));
}

#[test]
fn gpt_move_changes_both_copies_and_keeps_the_rest() {
    let g = gpt(DISK, &[(2048, 409_599), (819_200, 1_228_799)]);
    let up = gpt_move(&g.primary, &g.entries, &g.backup, 819_200, 411_648, 821_247).unwrap();
    let e = &up.entries[128..256];
    assert_eq!(u64_at(e, 32), 411_648);
    assert_eq!(u64_at(e, 40), 821_247);
    assert_eq!(e[0..32], g.entries[128..160], "type and unique GUID kept");
    assert_eq!(e[48..], g.entries[176..256], "attributes and name kept");
    assert_eq!(up.entries[..128], g.entries[..128]);
    assert!(header_ok(&up.primary_header, &up.entries));
    assert!(header_ok(&up.backup_header, &up.entries));
    let mv = |first, nf, nl| gpt_move(&g.primary, &g.entries, &g.backup, first, nf, nl);
    assert!(mv(819_200, 400_000, 800_000)
        .unwrap_err()
        .contains("overlap"));
    assert!(mv(2048, 10, 400_000).unwrap_err().contains("usable"));
    assert!(mv(12_345, 411_648, 500_000)
        .unwrap_err()
        .contains("no partition"));
}

/// Applies the writes of `new_table` to an in-memory disk.
fn written(scheme: NewScheme, blocks: u64, block: u64) -> Vec<u8> {
    let mut disk = vec![0xA5u8; (blocks * block) as usize];
    for (lba, data) in new_table(scheme, blocks, block, [7; 16]).unwrap() {
        let at = (lba * block) as usize;
        disk[at..at + data.len()].copy_from_slice(&data);
    }
    disk
}

#[test]
fn a_new_gpt_is_empty_and_valid_in_both_copies() {
    for block in [512u64, 4096] {
        let blocks = 64 * 1024 * 1024 / block;
        let disk = written(NewScheme::Gpt, blocks, block);
        let b = block as usize;
        // Protective MBR.
        assert_eq!(&disk[510..512], &[0x55, 0xAA]);
        assert_eq!(disk[446 + 4], 0xEE);
        assert_eq!(u32_at(&disk, 446 + 8), 1);
        assert_eq!(u32_at(&disk, 446 + 12) as u64, blocks - 1);
        let primary = &disk[b..2 * b];
        let loc = gpt_locate(primary, block).unwrap();
        assert_eq!(loc.entries_lba, 2);
        assert_eq!(loc.backup_lba, blocks - 1);
        let entries = &disk[2 * b..2 * b + loc.entries_len as usize];
        assert!(entries.iter().all(|&x| x == 0));
        assert!(header_ok(primary, entries));
        let backup = &disk[(blocks as usize - 1) * b..];
        assert!(header_ok(backup, entries));
        assert_eq!(u64_at(backup, 24), blocks - 1);
        assert_eq!(u64_at(backup, 32), 1);
        let backup_entries_lba = u64_at(backup, 72);
        let be = &disk[backup_entries_lba as usize * b..][..loc.entries_len as usize];
        assert!(be.iter().all(|&x| x == 0));
        let entry_blocks = 16384 / block;
        assert_eq!(u64_at(primary, 40), 2 + entry_blocks);
        assert_eq!(u64_at(primary, 48), blocks - 2 - entry_blocks);
        assert_eq!(&primary[56..72], &[7; 16]);
        // A partition can be added to it, covering 1 MiB to the end.
        let first = 1024 * 1024 / block;
        let up = gpt_add(
            primary,
            entries,
            backup,
            first,
            u64_at(primary, 48),
            EntryKind::BasicData,
            [1; 16],
            "",
        )
        .unwrap();
        assert!(header_ok(&up.primary_header, &up.entries));
        // The rest of the disk is untouched.
        assert_eq!(disk[1024 * 1024], 0xA5);
    }
}

#[test]
fn a_new_mbr_is_empty_and_clears_the_old_gpt() {
    let blocks = 64 * 1024 * 1024 / 512;
    let mut disk = written(NewScheme::Gpt, blocks, 512);
    for (lba, data) in new_table(NewScheme::Mbr, blocks, 512, [9; 16]).unwrap() {
        let at = lba as usize * 512;
        disk[at..at + data.len()].copy_from_slice(&data);
    }
    assert_eq!(&disk[510..512], &[0x55, 0xAA]);
    assert!(disk[446..510].iter().all(|&x| x == 0), "no partitions");
    assert_eq!(&disk[440..444], &[9; 4]);
    assert!(
        disk[512..34 * 512].iter().all(|&x| x == 0),
        "primary GPT gone"
    );
    let end = disk.len();
    assert!(
        disk[end - 33 * 512..].iter().all(|&x| x == 0),
        "backup GPT gone"
    );
    assert!(gpt_locate(&disk[512..1024], 512).is_err());
    // A partition can be added to it.
    assert!(mbr_add(
        &disk[..512],
        blocks,
        2048,
        blocks - 2048,
        EntryKind::BasicData
    )
    .is_ok());
}

#[test]
fn a_new_table_needs_room_and_a_sane_block_size() {
    assert!(new_table(NewScheme::Gpt, 40, 512, [0; 16]).is_err());
    assert!(new_table(NewScheme::Gpt, 1 << 20, 1000, [0; 16]).is_err());
}

#[test]
fn an_empty_mbr_is_recognised_and_nothing_else_is() {
    let blocks = 64 * 1024 * 1024 / 512;
    let mbr = &written(NewScheme::Mbr, blocks, 512)[..512];
    assert!(is_empty_mbr(mbr));
    let gpt = &written(NewScheme::Gpt, blocks, 512)[..512];
    assert!(!is_empty_mbr(gpt), "a protective MBR has an entry");
    let mut fat = vec![0u8; 512];
    fat[0] = 0xEB;
    fat[510] = 0x55;
    fat[511] = 0xAA;
    assert!(!is_empty_mbr(&fat), "a file system on the whole disk");
    assert!(!is_empty_mbr(&[0u8; 512]), "blank");
    let one = mbr_add(mbr, blocks, 2048, 4096, EntryKind::Fat32).unwrap();
    assert!(!is_empty_mbr(&one));
}

#[test]
fn crc32_by_words_matches_byte_by_byte() {
    let data: Vec<u8> = (0..10_007u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let mut crc = 0xFFFF_FFFFu32;
    for &b in &data {
        crc ^= b as u32;
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    for n in [0, 1, 7, 8, 9, 63, 10_007] {
        let mut c = 0xFFFF_FFFFu32;
        for &b in &data[..n] {
            c ^= b as u32;
            for _ in 0..8 {
                c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
            }
        }
        assert_eq!(crc32(&data[..n]), !c, "length {n}");
    }
    assert_eq!(crc32(&data), !crc);
}

// ------------------------------------------------------------ delete

#[test]
fn gpt_delete_removes_only_that_entry_in_both_copies() {
    // A partition followed by a small helper partition (like Apple_Boot):
    // deleting the first leaves the helper exactly as it was.
    let g = gpt(
        DISK,
        &[(2048, 409_599), (409_600, 411_647), (411_648, 819_199)],
    );
    let up = gpt_delete(&g.primary, &g.entries, &g.backup, 2048).unwrap();
    assert!(up.entries[..128].iter().all(|&b| b == 0), "entry cleared");
    assert_eq!(up.entries[128..], g.entries[128..], "the rest untouched");
    assert!(header_ok(&up.primary_header, &up.entries));
    assert!(header_ok(&up.backup_header, &up.entries));
    assert_eq!(up.primary_header[20..88], g.primary[20..88]);
    assert_eq!(up.backup_header[20..88], g.backup[20..88]);
    assert_eq!(up.backup_entries_lba, DISK - 33);
    // Nothing starts there (any more): refused.
    assert!(
        gpt_delete(&up.primary_header, &up.entries, &up.backup_header, 2048)
            .unwrap_err()
            .contains("no partition")
    );
    assert!(gpt_delete(&g.primary, &g.entries, &g.backup, 409_599).is_err());
    let mut bad = g.entries.clone();
    bad[200] ^= 1;
    assert!(gpt_delete(&g.primary, &bad, &g.backup, 2048)
        .unwrap_err()
        .contains("checksum"));
}

#[test]
fn mbr_delete_removes_only_that_primary_entry() {
    let s0 = mbr(&[
        (0x07, 2048, 409_600),
        (0xAB, 411_648, 2048),
        (0x0B, 413_696, 1000),
    ]);
    let out = mbr_delete(&s0, 2048).unwrap();
    assert_eq!(mbr_entry(&out, 0), (0, 0, 0));
    assert_eq!(mbr_entry(&out, 1), (0xAB, 411_648, 2048), "next entry kept");
    assert_eq!(mbr_entry(&out, 2), (0x0B, 413_696, 1000));
    assert_eq!(out[..446], s0[..446], "boot code and signature kept");
    assert_eq!(out[510..512], [0x55, 0xAA]);
    assert!(mbr_delete(&out, 2048).unwrap_err().contains("no partition"));
    // Never the extended partition itself, never a protective MBR.
    let (s0, _) = with_logical();
    assert!(mbr_delete(&s0, 2_152_664).is_err());
    assert!(mbr_delete(&mbr(&[(0xEE, 1, 1000)]), 1)
        .unwrap_err()
        .contains("GPT"));
}

#[test]
fn deletes_a_logical_partition_from_the_chain() {
    let ext = 2_000_000u64;
    let chain = vec![
        ebr(ext, (0x07, 63, 1000), (0x05, 2000, 1063)),
        ebr(ext + 2000, (0x83, 63, 1000), (0x05, 4000, 1063)),
        ebr(ext + 4000, (0x0B, 63, 1000), (0, 0, 0)),
    ];
    // The middle one: the first EBR links straight to the third.
    let (lba, s) = mbr_delete_logical(&chain, ext + 2000 + 63).unwrap();
    assert_eq!(lba, ext);
    assert_eq!(mbr_entry(&s, 0), (0x07, 63, 1000), "its own partition kept");
    assert_eq!(mbr_entry(&s, 1), (0x05, 4000, 1063));
    // The last one: the link before it ends the chain.
    let (lba, s) = mbr_delete_logical(&chain, ext + 4000 + 63).unwrap();
    assert_eq!(lba, ext + 2000);
    assert_eq!(mbr_entry(&s, 1), (0, 0, 0));
    // The first one: its EBR stays (the extended entry points to it), with
    // an empty partition entry and the same link.
    let (lba, s) = mbr_delete_logical(&chain, ext + 63).unwrap();
    assert_eq!(lba, ext);
    assert_eq!(mbr_entry(&s, 0), (0, 0, 0));
    assert_eq!(mbr_entry(&s, 1), (0x05, 2000, 1063));
    assert!(mbr_delete_logical(&chain, ext + 1).is_err());
}

/// Recomputes a header's checksum after a test changed it.
fn reseal(h: &mut [u8]) {
    h[16..20].fill(0);
    let crc = crc32(&h[..92]);
    h[16..20].copy_from_slice(&crc.to_le_bytes());
}

#[test]
fn gpt_layout_accepts_valid_tables_of_both_kinds() {
    let g = gpt(DISK, &[(2048, 4095)]);
    gpt_check_layout(&g.primary, &g.backup, DISK, B).unwrap();
    for block in [512u64, 4096] {
        let blocks = 64 * 1024 * 1024 / block;
        let disk = written(NewScheme::Gpt, blocks, block);
        let b = block as usize;
        let backup = &disk[(blocks as usize - 1) * b..];
        gpt_check_layout(&disk[b..2 * b], backup, blocks, block).unwrap();
    }
}

#[test]
fn gpt_layout_refuses_locations_that_would_write_onto_data() {
    let check = |g: &Gpt| gpt_check_layout(&g.primary, &g.backup, DISK, B);
    // Entry array inside the usable area (where partitions live).
    let mut g = gpt(DISK, &[]);
    g.primary[72..80].copy_from_slice(&4096u64.to_le_bytes());
    reseal(&mut g.primary);
    assert!(check(&g).unwrap_err().contains("entry array"));
    // An LBA so large that LBA × block size wraps around to byte 0.
    let mut g = gpt(DISK, &[]);
    g.primary[72..80].copy_from_slice(&(1u64 << 55).to_le_bytes());
    reseal(&mut g.primary);
    assert!(check(&g).is_err());
    // Backup header beyond the disk, or inside the usable area.
    for alt in [DISK, DISK + 100, 4096] {
        let mut g = gpt(DISK, &[]);
        g.primary[32..40].copy_from_slice(&alt.to_le_bytes());
        reseal(&mut g.primary);
        assert!(check(&g).is_err(), "backup at {alt}");
    }
    // Backup entries inside the usable area.
    let mut g = gpt(DISK, &[]);
    g.backup[72..80].copy_from_slice(&4096u64.to_le_bytes());
    reseal(&mut g.backup);
    assert!(check(&g).unwrap_err().contains("backup entry array"));
    // Backup header damaged, or not the one at that place.
    let mut g = gpt(DISK, &[]);
    g.backup[72] ^= 1;
    assert!(check(&g).unwrap_err().contains("checksum"));
    let mut g = gpt(DISK, &[]);
    g.backup[24..32].copy_from_slice(&5u64.to_le_bytes());
    reseal(&mut g.backup);
    assert!(check(&g).unwrap_err().contains("match"));
    // Primary claiming to be somewhere else.
    let mut g = gpt(DISK, &[]);
    g.primary[24..32].copy_from_slice(&7u64.to_le_bytes());
    reseal(&mut g.primary);
    assert!(check(&g).is_err());
}
