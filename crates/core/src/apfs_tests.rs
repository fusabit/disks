use super::*;

const BS: usize = 4096;

fn seal(b: &mut [u8]) {
    let c = checksum(b);
    b[..8].copy_from_slice(&c.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], at: usize, v: u64) {
    b[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn nxsb(xid: u64, omap: u64, volumes: &[u64]) -> Vec<u8> {
    let mut b = vec![0u8; BS];
    put64(&mut b, 16, xid);
    put32(&mut b, 24, 0x8000_0001);
    b[32..36].copy_from_slice(b"NXSB");
    put32(&mut b, 36, BS as u32);
    put64(&mut b, 40, 2560);
    put32(&mut b, 104, 2); // checkpoint descriptor area: blocks 1..2
    put64(&mut b, 112, 1);
    put64(&mut b, 160, omap);
    put32(&mut b, 180, 100);
    for (i, v) in volumes.iter().enumerate() {
        put64(&mut b, 184 + 8 * i, *v);
    }
    seal(&mut b);
    b
}

fn apsb(name: &str, role: u16, blocks: u64) -> Vec<u8> {
    let mut b = vec![0u8; BS];
    put32(&mut b, 24, 0x0d);
    b[32..36].copy_from_slice(b"APSB");
    put64(&mut b, 88, blocks);
    b[704..704 + name.len()].copy_from_slice(name.as_bytes());
    b[964..966].copy_from_slice(&role.to_le_bytes());
    seal(&mut b);
    b
}

/// A B-tree node with fixed 16-byte keys and `val_len`-byte values.
fn node(flags: u16, level: u16, entries: &[((u64, u64), Vec<u8>)]) -> Vec<u8> {
    let mut b = vec![0u8; BS];
    put32(&mut b, 24, 0x4000_0003);
    b[32..34].copy_from_slice(&(flags | BTNODE_FIXED_KV_SIZE).to_le_bytes());
    b[34..36].copy_from_slice(&level.to_le_bytes());
    put32(&mut b, 36, entries.len() as u32);
    let toc_len = 4 * entries.len();
    b[40..42].copy_from_slice(&0u16.to_le_bytes());
    b[42..44].copy_from_slice(&(toc_len as u16).to_le_bytes());
    let keys = 56 + toc_len;
    let vals_end = if flags & BTNODE_ROOT != 0 {
        BS - BTREE_INFO
    } else {
        BS
    };
    let mut v_off = 0usize;
    for (i, ((oid, xid), val)) in entries.iter().enumerate() {
        let k = 16 * i;
        put64(&mut b, keys + k, *oid);
        put64(&mut b, keys + k + 8, *xid);
        v_off += val.len();
        b[vals_end - v_off..vals_end - v_off + val.len()].copy_from_slice(val);
        b[56 + 4 * i..58 + 4 * i].copy_from_slice(&(k as u16).to_le_bytes());
        b[58 + 4 * i..60 + 4 * i].copy_from_slice(&(v_off as u16).to_le_bytes());
    }
    seal(&mut b);
    b
}

fn leaf_val(paddr: u64) -> Vec<u8> {
    let mut v = vec![0u8; 16];
    put64(&mut v, 8, paddr);
    v
}

/// Blocks of a small container: an old superblock at block 0 and a newer
/// one in the checkpoint area (block 2), an object map (3) whose tree is
/// an index root (4) over two leaves (5, 6), and volumes 1026 (two
/// versions), 1027 and 1028.
fn container() -> Vec<Vec<u8>> {
    let mut blocks = vec![vec![0u8; BS]; 12];
    blocks[0] = nxsb(3, 99, &[1026]); // stale: points nowhere useful
    blocks[1] = vec![0u8; BS]; // a checkpoint map, not a superblock
    blocks[2] = nxsb(9, 3, &[1026, 1027, 1028]);
    let mut omap = vec![0u8; BS];
    put32(&mut omap, 24, 0x4000_000b);
    put64(&mut omap, 48, 4);
    seal(&mut omap);
    blocks[3] = omap;
    blocks[4] = node(
        BTNODE_ROOT,
        1,
        &[
            ((1026, 1), 5u64.to_le_bytes().to_vec()),
            ((1027, 1), 6u64.to_le_bytes().to_vec()),
        ],
    );
    blocks[5] = node(
        BTNODE_LEAF,
        0,
        &[
            ((1026, 2), leaf_val(7)),
            ((1026, 8), leaf_val(8)),
            ((1026, 12), leaf_val(11)), // newer than the checkpoint: ignored
        ],
    );
    blocks[6] = node(
        BTNODE_LEAF,
        0,
        &[((1027, 4), leaf_val(9)), ((1028, 4), leaf_val(10))],
    );
    blocks[7] = apsb("Old Preboot", 0x10, 1);
    blocks[8] = apsb("Preboot", 0x10, 100);
    blocks[9] = apsb("Fotos", 0, 2000);
    blocks[10] = apsb("Backup", 0, 50);
    blocks[11] = apsb("Wrong", 0, 1);
    blocks
}

fn reader(blocks: Vec<Vec<u8>>) -> impl FnMut(u64, u64) -> Option<Vec<u8>> {
    let disk: Vec<u8> = blocks.concat();
    move |at, len| {
        disk.get(at as usize..(at + len) as usize)
            .map(<[u8]>::to_vec)
    }
}

#[test]
fn reads_the_latest_checkpoint_and_its_volumes() {
    let c = read(&mut reader(container())).unwrap();
    assert_eq!(c.block_size, 4096);
    assert_eq!(c.block_count, 2560);
    let names: Vec<&str> = c.volumes.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(names, ["Preboot", "Fotos", "Backup"]);
    // The name skips macOS's own volumes; the space is what they use.
    assert_eq!(c.name().as_deref(), Some("Fotos"));
    assert_eq!(c.used(), (100 + 2000 + 50) * 4096);
    assert!(c.volumes[0].os_internal() && !c.volumes[1].os_internal());
}

#[test]
fn damage_or_another_file_system_is_not_read() {
    // Not APFS.
    assert_eq!(read(&mut reader(vec![vec![0u8; BS]; 4])), None);
    // A volume superblock with a bad checksum is left out.
    let mut blocks = container();
    blocks[9][700] ^= 1;
    let c = read(&mut reader(blocks)).unwrap();
    assert_eq!(c.name().as_deref(), Some("Backup"));
    // A damaged object map: no volumes can be found.
    let mut blocks = container();
    blocks[3][100] ^= 1;
    assert_eq!(read(&mut reader(blocks)), None);
    // A broken checkpoint superblock falls back to block 0's.
    let mut blocks = container();
    blocks[2][300] ^= 1;
    blocks[0] = nxsb(3, 3, &[1027]);
    let c = read(&mut reader(blocks)).unwrap();
    assert!(c.volumes.is_empty(), "1027 did not exist at xid 3");
    // A truncated partition: the container, but no volume found.
    let mut blocks = container();
    blocks.truncate(5);
    assert_eq!(read(&mut reader(blocks)).map(|c| c.volumes.len()), Some(0));
}

#[test]
fn only_macos_volumes_still_give_a_name() {
    let c = Container {
        block_size: 4096,
        block_count: 1,
        volumes: vec![
            Volume {
                name: "Preboot".into(),
                role: 0x10,
                used: 1,
            },
            Volume {
                name: "Macintosh HD".into(),
                role: 0x1,
                used: 1,
            },
        ],
    };
    assert_eq!(c.name().as_deref(), Some("Macintosh HD"));
}
