//! The helper says which version and build it is: `--version` alone, and
//! as the first line of every run (also in the log), so a test run shows
//! which helper it used.

use std::process::Command;

const HELPER: &str = env!("CARGO_BIN_EXE_fusabit-helper");

#[test]
fn version_names_the_package_version_and_the_build() {
    let v = fusabit_helper::VERSION;
    assert!(v.starts_with(env!("CARGO_PKG_VERSION")), "{v}");
    let build = v
        .split_once(" (build ")
        .and_then(|(_, b)| b.strip_suffix(')'))
        .unwrap_or_else(|| panic!("{v}"));
    assert!(
        build == "unknown"
            || build
                .trim_end_matches("+dirty")
                .bytes()
                .all(|b| b.is_ascii_hexdigit()),
        "{build}"
    );
}

#[test]
fn version_flag_prints_it_and_does_nothing_else() {
    let out = Command::new(HELPER).arg("--version").output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim_end(),
        format!("fusabit-helper {}", fusabit_helper::VERSION)
    );
}

#[test]
fn every_run_starts_by_naming_the_helper() {
    // Bad arguments: refused before any file or disk is looked at.
    let out = Command::new(HELPER).arg("nonsense").output().unwrap();
    assert_eq!(out.status.code(), Some(64), "{out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.lines().next(),
        Some(format!("fusabit-helper {}", fusabit_helper::VERSION).as_str()),
        "{stdout}"
    );
    assert!(stdout.contains("fusabit-helper: exit 64"));
}
