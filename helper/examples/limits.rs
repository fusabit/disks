//! Development and tests only (never bundled): prints the resize range
//! the app gets from core for each partition of one disk, one per line,
//! tab-separated: `<id>\t<fs key>\t<start>\t<current>\t<min>\t<max>\t
//! <min start>\t<max end>\t<reason>\t<size reason>\t<move reason>` (each
//! reason `-` when there is none), and the first line
//! `min\t<fs key>=<bytes> …` with each file system's smallest new
//! partition (`NewFs::min_size`). `scripts/test-min-size.sh` uses it.
//! Read-only: it only scans, like the app.
//!
//!   cargo run -q -p fusabit-helper --example limits -- disk7

use fusabit_core::ops::{self, NewFs, Policy};

fn main() {
    let disk = std::env::args().nth(1).expect("usage: limits <disk>");
    let mins: Vec<String> = NewFs::ALL
        .iter()
        .map(|f| format!("{}={}", f.kind().key(), f.min_size()))
        .collect();
    println!("min\t{}", mins.join(" "));
    let inv = fusabit_helper::discover().expect("scan");
    let plan = ops::plan(&inv, &[], Policy::from_images_only(Some("1")));
    let p = plan
        .previews
        .iter()
        .find(|p| p.disk == disk)
        .expect("no such disk");
    let d = inv
        .disks
        .iter()
        .find(|d| d.id == disk)
        .expect("no such disk");
    for r in &p.resize {
        let fs = d
            .partitions
            .iter()
            .find(|q| q.id == r.partition)
            .map_or("-", |q| q.fs.key());
        println!(
            "{}\t{fs}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            r.partition,
            r.start,
            r.current,
            r.min,
            r.max,
            r.min_start,
            r.max_end,
            r.reason.as_deref().unwrap_or("-"),
            r.size_reason.as_deref().unwrap_or("-"),
            r.move_reason.as_deref().unwrap_or("-")
        );
    }
}
