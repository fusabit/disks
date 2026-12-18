//! `fusabit-reader`: the Windows service "Fusabit Disks Partition Reader"
//! (`FusabitDisksReader`), installed with the app.
//!
//! The app runs without administrator rights, and Windows lets only
//! administrators (and the system) read a disk directly. So the app can't
//! tell which file system an unmounted partition holds when Windows itself
//! can't read it (ext2/3/4, HFS+, APFS): it showed "Unknown" after every
//! restart. This service answers exactly that question and nothing else:
//!
//! - It only reads. It opens a disk with read access only and reads the
//!   first 4 KiB of one partition (`disk_io::winprobe::read_partition_head`,
//!   the only device access it has); it writes nothing anywhere: no files,
//!   no log, no registry, no device.
//! - It answers one request per connection on a local named pipe
//!   (`core::reader::PIPE_NAME`; its ACL lets only interactively logged-on
//!   users connect, never the network): a disk number and a partition
//!   start, both checked against the disk's own partition table read for
//!   that request. Anything else is refused (`core::reader::parse_request`).
//!   No paths, no commands, nothing else from the client.
//! - Its answer is the file system, label, size and space in use
//!   (`core::reader::ReadAnswer`).
//!
//! The installer registers it as LocalSystem (the least account Windows
//! lets read a raw disk) with a write-restricted service SID and only
//! SeChangeNotifyPrivilege (see `app/src-tauri/windows/installer-hooks.nsh`
//! and `reader/SECURITY.md`).

#[cfg(windows)]
mod service;

use fusabit_core::identify::identify;
use fusabit_core::reader::{parse_request, ReadAnswer};

/// "0.2.0 (build 2ae6822abcde)".
pub const VERSION: &str = concat!(
    env!("CARGO_PKG_VERSION"),
    " (build ",
    env!("FUSABIT_BUILD"),
    ")"
);

/// The answer to one request line: refused unless it is exactly a
/// request (`parse_request`); otherwise what `read` (the device access:
/// the partition's length and first bytes, from the disk's own table)
/// gives, identified by core. Pure apart from `read`.
pub fn answer_for(
    request: &[u8],
    read: impl FnOnce(u32, u64) -> Result<(u64, Vec<u8>), String>,
) -> ReadAnswer {
    match parse_request(request) {
        Ok(r) => match read(r.disk, r.start) {
            Ok((len, head)) => ReadAnswer::found(identify(&head), len),
            Err(e) => ReadAnswer::refused(e),
        },
        Err(e) => ReadAnswer::refused(e),
    }
}

/// The answer as the one line the service writes.
pub fn answer_line(a: &ReadAnswer) -> Vec<u8> {
    let mut line = serde_json::to_vec(a).unwrap_or_else(|_| b"{}".to_vec());
    line.push(b'\n');
    line
}

fn main() -> std::process::ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args == ["--version"] {
        println!("fusabit-reader {VERSION}");
        return std::process::ExitCode::SUCCESS;
    }
    if !args.is_empty() {
        eprintln!("usage: fusabit-reader --version (otherwise it runs only as a Windows service)");
        return std::process::ExitCode::from(64);
    }
    #[cfg(windows)]
    {
        service::run()
    }
    #[cfg(not(windows))]
    {
        eprintln!("fusabit-reader is a Windows service.");
        std::process::ExitCode::from(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fusabit_core::probe::PROBE_LEN;

    fn ext4(label: &str) -> Vec<u8> {
        let mut b = vec![0u8; PROBE_LEN];
        let sb = 1024;
        b[sb + 0x04..sb + 0x08].copy_from_slice(&1000u32.to_le_bytes());
        b[sb + 0x0C..sb + 0x10].copy_from_slice(&10u32.to_le_bytes());
        b[sb + 0x18..sb + 0x1C].copy_from_slice(&2u32.to_le_bytes());
        b[sb + 0x38..sb + 0x3A].copy_from_slice(&0xEF53u16.to_le_bytes());
        b[sb + 0x60..sb + 0x64].copy_from_slice(&(0x40u32 | 0x200).to_le_bytes());
        b[sb + 0x78..sb + 0x78 + label.len()].copy_from_slice(label.as_bytes());
        b
    }

    #[test]
    fn a_request_reads_exactly_the_partition_it_names() {
        let mut asked = None;
        let a = answer_for(b"fusabit-reader 1 2 1048576\n", |d, s| {
            asked = Some((d, s));
            Ok((300 << 20, ext4("linux")))
        });
        assert_eq!(asked, Some((2, 1 << 20)));
        assert_eq!(a.fs.as_deref(), Some("ext4"));
        assert_eq!(a.label.as_deref(), Some("linux"));
        assert_eq!(a.size, 300 << 20);
        assert_eq!(a.used, Some(990 * 4096));
        assert_eq!(a.error, None);
    }

    #[test]
    fn a_bad_request_never_reaches_the_disk() {
        for bad in [
            &b"fusabit-reader 1 2 1048577\n"[..],
            b"fusabit-reader 1 2 1048576",
            b"C:\\Windows\\System32\\config\\SAM\n",
            b"fusabit-reader 1 2 1048576\nfusabit-reader 1 3 0\n",
            &[0xFFu8; 64][..],
        ] {
            let a = answer_for(bad, |_, _| panic!("read for a bad request"));
            assert!(a.error.is_some() && a.fs.is_none() && a.size == 0);
        }
    }

    #[test]
    fn a_refusal_from_the_disk_says_only_why() {
        let a = answer_for(b"fusabit-reader 1 2 1048576\n", |_, _| {
            Err("no partition starts there".into())
        });
        assert_eq!(a, ReadAnswer::refused("no partition starts there"));
        let line = answer_line(&a);
        assert!(line.ends_with(b"\n") && line.len() < fusabit_core::reader::MAX_ANSWER_BYTES);
    }

    #[test]
    fn the_longest_answer_fits_what_the_app_reads() {
        let long = "\u{10FFFF}".repeat(1000);
        let a = ReadAnswer::found(
            fusabit_core::identify::Found {
                fs: Some(fusabit_core::FsKind::Ext4),
                name: Some(long),
                used: Some(u64::MAX),
            },
            u64::MAX,
        );
        assert!(answer_line(&a).len() < fusabit_core::reader::MAX_ANSWER_BYTES);
    }
}
