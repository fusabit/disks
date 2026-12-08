//! Development and tests only (never bundled): prints the layout the app's
//! preview (`core::ops::plan`) shows for a helper request, one partition
//! per line: `<start> <size> <file system>`, file system `-` for a
//! partition the queue leaves as it is (whose start and size still count).
//! `scripts/test-create-delete.sh` compares it with the real table after
//! Apply. Read-only: it only scans.
//!
//!   cargo run -q -p fusabit-helper --example preview -- request.json

use fusabit_core::ops::{self, Policy, RegionContent};
use fusabit_helper::protocol::Request;

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: preview <request.json>");
    let req: Request = serde_json::from_slice(&std::fs::read(path).expect("read the request"))
        .expect("parse the request");
    let inv = fusabit_helper::discover().expect("scan");
    let plan = ops::plan(&inv, &req.operations, Policy::from_images_only(Some("1")));
    if let Some(e) = plan.error {
        eprintln!("the plan is refused: {}", e.message);
        std::process::exit(1);
    }
    for p in plan.previews.iter().filter(|p| req.disks.contains(&p.disk)) {
        for r in &p.regions {
            let fs = match &r.content {
                RegionContent::Free => continue,
                RegionContent::New { fs, .. } => fs.key().to_string(),
                RegionContent::Existing { partition } => p
                    .formats
                    .iter()
                    .find(|f| &f.partition == partition)
                    .map_or("-".to_string(), |f| f.fs.key().to_string()),
            };
            println!("{} {} {fs}", r.offset, r.size);
        }
    }
}
