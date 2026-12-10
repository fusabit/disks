//! `fusabit-helper --request <file> --events <file>`: see `unix_main.rs`.
//!
//! Only the macOS helper exists so far. The Windows helper (started
//! through UAC once per Apply) comes with the first change on Windows; until
//! then this binary refuses to run there.

#[cfg(unix)]
mod unix_main;

#[cfg(unix)]
fn main() -> std::process::ExitCode {
    unix_main::main()
}

#[cfg(not(unix))]
fn main() -> std::process::ExitCode {
    eprintln!("fusabit-helper: not available on this platform yet");
    println!("fusabit-helper: exit 64");
    std::process::ExitCode::from(64)
}
