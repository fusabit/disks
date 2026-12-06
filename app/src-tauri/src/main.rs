// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // `--self-check`: print where the helper and the tools are found, and
    // exit; no window, no disk access (scripts/build-mac.sh uses it).
    if std::env::args().nth(1).as_deref() == Some("--self-check") {
        std::process::exit(fusabit_disks_lib::self_check());
    }
    fusabit_disks_lib::run()
}
