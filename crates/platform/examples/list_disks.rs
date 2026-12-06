//! Print the disk inventory as JSON. Read-only: runs only
//! `diskutil list -plist` and `diskutil info -plist <id>`.
//!
//!     cargo run -p fusabit-platform --example list_disks

#[cfg(target_os = "macos")]
fn main() {
    match fusabit_platform::discover() {
        Ok(inv) => println!("{}", serde_json::to_string_pretty(&inv).unwrap()),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn main() {
    eprintln!("disk discovery is only implemented for macOS so far");
}
