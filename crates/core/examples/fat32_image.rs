//! Development only (never bundled): writes an empty FAT32 file system
//! made by our own formatter (`fusabit_core::fat32`) into an existing
//! scratch file, `len` bytes at byte `start`, so build scripts can test the
//! bundled fatresize on a file. Refuses anything but a regular file.
//!
//!     cargo run -p fusabit-core --example fat32_image -- <file> <start> <len>

use std::fs::OpenOptions;
use std::io::{Seek, SeekFrom, Write};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, path, start, len] = &args[..] else {
        eprintln!("usage: fat32_image <file> <start> <len>");
        std::process::exit(64);
    };
    let (start, len): (u64, u64) = match (start.parse(), len.parse()) {
        (Ok(s), Ok(l)) => (s, l),
        _ => {
            eprintln!("start and len are byte counts");
            std::process::exit(64);
        }
    };
    let meta = std::fs::symlink_metadata(path).unwrap_or_else(|e| {
        eprintln!("{path}: {e}");
        std::process::exit(1);
    });
    if !meta.is_file() || start.checked_add(len).map_or(true, |e| e > meta.len()) {
        eprintln!("{path} is not a regular file holding that range");
        std::process::exit(1);
    }
    let v = fusabit_core::fat32::Volume {
        label: "FUSTEST",
        serial: 0x1234_5678,
        hidden_sectors: start / 512,
        made: 1_800_000_000,
    };
    let (_, writes) = fusabit_core::fat32::format(len, 512, &v).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1);
    });
    let mut f = OpenOptions::new().write(true).open(path).unwrap();
    for w in writes {
        f.seek(SeekFrom::Start(start + w.offset)).unwrap();
        match w.data {
            fusabit_core::fat32::Data::Bytes(b) => f.write_all(&b).unwrap(),
            fusabit_core::fat32::Data::Zeros(n) => {
                let zero = vec![0u8; 1 << 20];
                let mut left = n;
                while left > 0 {
                    let k = left.min(zero.len() as u64) as usize;
                    f.write_all(&zero[..k]).unwrap();
                    left -= k as u64;
                }
            }
        }
    }
    f.sync_all().unwrap();
}
