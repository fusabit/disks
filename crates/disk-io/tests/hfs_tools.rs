//! The bundled HFS+ tools on Windows (`scripts/windows/build-fs-tools.ps1`)
//! on a plain file: format a region in the middle, check it, damage it,
//! repair it, and never touch a byte outside the region. Touches no disk.
//! Skipped when the tools have not been built.
#![cfg(windows)]

use std::path::PathBuf;
use std::process::Command;

fn tool(name: &str) -> Option<PathBuf> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/fs-tools/bin")
        .join(format!("{name}.exe"));
    p.is_file().then_some(p)
}

const MIB: u64 = 1 << 20;

#[test]
fn hfs_tools_work_on_one_range_of_a_file_only() {
    let (Some(newfs), Some(fsck)) = (tool("newfs_hfs"), tool("fsck_hfs")) else {
        eprintln!("skipped: run scripts/windows/build-fs-tools.ps1 first");
        return;
    };
    let dir = std::env::temp_dir().join(format!("fusabit-hfs-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let img = dir.join("image.bin");
    std::fs::write(&img, vec![0xA5u8; (96 * MIB) as usize]).unwrap();
    let (start, len) = (8 * MIB, 64 * MIB);
    let dev = format!("{}@{start}+{len}", img.display());
    let run = |exe: &PathBuf, args: &[&str]| {
        let out = Command::new(exe).args(args).arg(&dev).output().unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned()
                + &String::from_utf8_lossy(&out.stderr),
        )
    };
    let untouched = || {
        let d = std::fs::read(&img).unwrap();
        let (a, b) = (start as usize, (start + len) as usize);
        d[..a].iter().all(|&x| x == 0xA5) && d[b..].iter().all(|&x| x == 0xA5)
    };

    let (code, text) = run(&newfs, &["-J", "-v", "Fusabit Test"]);
    assert_eq!(code, Some(0), "{text}");
    assert!(untouched(), "newfs_hfs wrote outside its range");
    let d = std::fs::read(&img).unwrap();
    assert_eq!(&d[(start + 1024) as usize..(start + 1026) as usize], b"H+");

    let (code, text) = run(&fsck, &["-n", "-f"]);
    assert_eq!(code, Some(0), "{text}");
    assert!(text.contains("appears to be OK"), "{text}");

    // A wrong free-block count in the volume header.
    let mut d = std::fs::read(&img).unwrap();
    let at = (start + 1024 + 48) as usize;
    d[at..at + 4].copy_from_slice(&7u32.to_be_bytes());
    std::fs::write(&img, &d).unwrap();
    let (code, text) = run(&fsck, &["-n", "-f"]);
    assert_eq!(code, Some(8), "{text}");
    assert_eq!(
        fusabit_core::check::fsck_hfs_status(code, &text),
        fusabit_core::check::CheckStatus::Problems
    );
    let (code, text) = run(&fsck, &["-y", "-f"]);
    assert_eq!(code, Some(0), "{text}");
    let (code, text) = run(&fsck, &["-n", "-f"]);
    assert_eq!(code, Some(0), "{text}");
    assert!(untouched(), "fsck_hfs wrote outside its range");

    // A range past the end of the file is refused before anything runs.
    let bad = format!("{}@{}+{len}", img.display(), 64 * MIB);
    let out = Command::new(&newfs)
        .args(["-v", "X"])
        .arg(&bad)
        .output()
        .unwrap();
    assert_ne!(out.status.code(), Some(0));
    assert!(untouched());
    let _ = std::fs::remove_dir_all(&dir);
}
