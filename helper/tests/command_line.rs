//! Runs the real helper binary with the command line the app builds
//! (`protocol::arguments`). Touches no disk: the requests are refused
//! before anything runs (the scan is read-only). macOS only, like the helper.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Command;

use fusabit_helper::protocol::arguments;

const HELPER: &str = env!("CARGO_BIN_EXE_fusabit-helper");

fn private_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("fusabit-cl-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::DirBuilder::new().mode(0o700).create(&d).unwrap();
    fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).unwrap();
    d
}

#[test]
fn the_apps_command_line_reaches_the_checks_and_reports() {
    let d = private_dir("ok");
    let (r, e) = (d.join("request.json"), d.join("events.jsonl"));
    // An unsupported version: refused after the files were accepted.
    fs::write(&r, r#"{"version":99,"disks":["disk4"],"operations":[]}"#).unwrap();
    let out = Command::new(HELPER)
        .args(arguments(&r, &e))
        .env("FUSABIT_IMAGES_ONLY", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).ends_with("fusabit-helper: exit 2\n"));
    let events = fs::read_to_string(&e).unwrap();
    assert!(
        events.contains(r#""type":"refused""#) && events.contains("protocol version"),
        "{events}"
    );
    fs::remove_dir_all(&d).unwrap();
}

#[test]
fn bare_paths_are_bad_arguments() {
    // What the first Authorization Services version passed.
    let d = private_dir("bare");
    let (r, e) = (d.join("request.json"), d.join("events.jsonl"));
    fs::write(&r, "{}").unwrap();
    let out = Command::new(HELPER).arg(&r).arg(&e).output().unwrap();
    assert_eq!(out.status.code(), Some(64));
    assert!(String::from_utf8_lossy(&out.stdout).contains("fusabit-helper: exit 64"));
    assert!(!e.exists());
    fs::remove_dir_all(&d).unwrap();
}
