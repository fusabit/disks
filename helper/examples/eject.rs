//! Development only (`scripts/test-eject.sh`): ejects one disk the way
//! the app's Disk → Eject does and prints the result. Disk images only.
//!
//! cargo run -p fusabit-helper --example eject -- disk5

#[cfg(not(unix))]
fn main() {
    eprintln!("eject is macOS only");
}

#[cfg(unix)]
fn main() {
    let disk = std::env::args().nth(1).expect("usage: eject <diskN>");
    let inv = fusabit_helper::discover().expect("scan");
    let policy = fusabit_core::ops::Policy::from_images_only(Some("1"));
    match fusabit_helper::release::eject(&inv, &disk, policy) {
        Ok(in_use) if in_use.is_empty() => println!("ejected"),
        Ok(in_use) => {
            for u in in_use {
                println!(
                    "in use: {} ({}): {}",
                    u.name,
                    u.partition,
                    u.apps.join(", ")
                );
            }
        }
        Err(e) => {
            println!("error: {e}");
            std::process::exit(1);
        }
    }
}
