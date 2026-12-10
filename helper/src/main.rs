//! `fusabit-helper --request <file> --events <file>`: see `main_impl.rs`.
//! The same helper on macOS (as root through the authorization prompt for
//! physical disks) and Windows (elevated through UAC, once per Apply).

mod main_impl;

fn main() -> std::process::ExitCode {
    main_impl::main()
}
