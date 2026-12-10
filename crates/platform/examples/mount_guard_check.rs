//! Development check on the test disk image only: holds a MountGuard on
//! the given disk for a few seconds while the caller tries to mount.
//!   cargo run -p fusabit-platform --example mount_guard_check -- disk4 5
#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("mount_guard_check is macOS only");
}

#[cfg(target_os = "macos")]
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let disk = &args[1];
    let secs: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(5);
    let out = std::process::Command::new("/usr/sbin/diskutil")
        .args(["info", disk])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("Disk Image"),
        "{disk} is not a disk image; refusing"
    );
    let g = fusabit_platform::macos::mount_guard::MountGuard::new(disk).unwrap();
    println!("guard on {disk}");
    std::thread::sleep(std::time::Duration::from_secs(secs));
    println!("declined: {:?}", g.declined());
}
