// Prevents an extra console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // `--self-check`: print where the helper and the tools are found, and
    // exit; no window, no disk access (scripts/build-mac.sh uses it).
    if std::env::args().nth(1).as_deref() == Some("--self-check") {
        std::process::exit(fusabit_disks_lib::self_check());
    }
    // `--window-test` (Windows): opens and closes the About window, then
    // the main window; the process must end by itself (build-windows.ps1).
    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some("--window-test") {
        std::process::exit(fusabit_disks_lib::window_test());
    }
    // `--scan [--identify] [--disk PhysicalDriveN]` (Windows): prints the
    // disk list exactly as the app reads it at start (with the reader
    // service), optionally after "Identify partition types"; for
    // scripts/windows/test-apply.ps1. Reads only.
    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some("--scan") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(fusabit_disks_lib::scan_cli(&args));
    }
    // `--ask-reader <disk number> [start]` (Windows): asks the reader
    // service about that disk's partitions, prints its raw answers and
    // whether the app uses them. Reads only.
    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some("--ask-reader") {
        let args: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(fusabit_disks_lib::ask_reader_cli(&args));
    }
    fusabit_disks_lib::run()
}
