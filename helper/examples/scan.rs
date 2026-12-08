//! Development and tests only (never bundled): prints what the app shows
//! for each partition of one disk, one per line, tab-separated:
//! `<id>\t<file system key>\t<shown name>\t<mount point or ->`. An APFS
//! partition is mounted when any volume of its container is.
//! `scripts/test-rename.sh` checks names and the "Mounted" state with it.
//! Read-only: it only scans, like the app.
//!
//!   cargo run -q -p fusabit-helper --example scan -- disk7

fn main() {
    let disk = std::env::args().nth(1).expect("usage: scan <disk>");
    let inv = fusabit_helper::discover().expect("scan");
    let d = inv
        .disks
        .iter()
        .find(|d| d.id == disk)
        .expect("no such disk");
    for p in &d.partitions {
        let mount = p.mount_point.clone().or_else(|| {
            p.apfs_container
                .as_ref()
                .and_then(|c| c.volumes.iter().find_map(|v| v.mount_point.clone()))
        });
        println!(
            "{}\t{}\t{}\t{}",
            p.id,
            p.fs.key(),
            p.display_name,
            mount.as_deref().unwrap_or("-")
        );
    }
}
