//! Print the disk inventory as JSON. Read-only: runs only
//! `diskutil list -plist` and `diskutil info -plist <id>` (macOS) or one
//! PowerShell query of the Storage Management classes (Windows).
//!
//!     cargo run -p fusabit-platform --example list_disks

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn main() {
    match fusabit_platform::discover() {
        Ok(inv) => println!("{}", serde_json::to_string_pretty(&inv).unwrap()),
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn main() {
    eprintln!("disk discovery is only implemented for macOS and Windows so far");
}
