//! The Windows test scripts print the helper's UTF-8 output correctly on
//! Windows PowerShell 5.1 (which reads files and writes to the console in
//! the legacy code page unless told otherwise): “Renamed” once showed as
//! "â€œRenamedâ€".

use std::path::Path;

fn script(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../scripts/windows")
        .join(name);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn test_apply_reads_and_prints_utf8() {
    let s = script("test-apply.ps1");
    assert!(s.contains("[Console]::OutputEncoding = [Text.Encoding]::UTF8"));
    for line in s.lines().filter(|l| l.contains("Get-Content")) {
        assert!(
            line.contains("-Encoding UTF8"),
            "reads without UTF-8: {line}"
        );
    }
}

#[test]
fn windows_scripts_are_plain_ascii() {
    // Without a BOM, PowerShell 5.1 reads a script as ANSI: any other
    // character would be garbled in the script itself.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/windows");
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.ends_with(".ps1") {
            assert!(script(&name).is_ascii(), "{name} is not plain ASCII");
        }
    }
}

/// Every Windows script is valid Windows PowerShell (parsed by the real
/// parser; nothing runs). Windows only.
#[test]
#[cfg(windows)]
fn windows_scripts_parse() {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let ps = Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/windows");
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        if !e.file_name().to_string_lossy().ends_with(".ps1") {
            continue;
        }
        let check = r#"
$t = $null; $e = $null
[void][System.Management.Automation.Language.Parser]::ParseFile($env:FUSABIT_SCRIPT, [ref]$t, [ref]$e)
if ($e.Count) { $e | ForEach-Object { "$($_.Extent.StartLineNumber): $($_.Message)" }; exit 1 }
"#;
        let out = std::process::Command::new(&ps)
            .args([
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                check,
            ])
            .env("FUSABIT_SCRIPT", e.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}: {}",
            e.path().display(),
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

/// The test VHD's setup opens no Explorer window: automount is off while
/// it partitions, no partition gets a letter before it is formatted, and
/// test-apply asks for none at all.
#[test]
fn test_vhd_setup_gives_no_letter_before_formatting() {
    let make = script("make-test-vhd.ps1").replace("\r\n", "\n");
    assert!(make.contains("Set-Automount $false"));
    assert!(make.contains("finally {\n    if ($automount) { Set-Automount $true }"));
    for line in make.lines().filter(|l| l.contains("New-Partition")) {
        assert!(line.contains("-AssignDriveLetter:$false"), "{line}");
    }
    assert!(
        !make.contains("| Format-Volume"),
        "formats only through Format-Quietly"
    );
    let letters = make
        .find("Add-PartitionAccessPath -AssignDriveLetter")
        .unwrap();
    assert!(letters > make.find("Set-Automount $true").unwrap());
    let common = script("test-vhd-common.ps1");
    assert!(common.contains("[IO.Directory]::Delete($dir, $false)"));
    assert!(!common.contains("-Recurse"));
    let apply = script("test-apply.ps1");
    assert!(apply.contains("make-test-vhd.ps1') -NoLetters"));
    assert!(apply.contains("& $Helper --version"));
}

/// The tasks test-apply.ps1 sends are requests the helper accepts, and the
/// script covers every task and the HFS+/APFS steps.
#[test]
fn test_apply_sends_tasks_the_helper_understands() {
    use fusabit_helper::protocol::{Request, Task};
    let script = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/windows/test-apply.ps1"),
    )
    .unwrap();
    for (task, json) in [
        (
            Task::Check { partition: None },
            r#"{"kind":"check","partition":null}"#,
        ),
        (
            Task::Check {
                partition: Some("Harddisk4Partition2".into()),
            },
            r#"{"kind":"check","partition":"Harddisk4Partition2"}"#,
        ),
        (
            Task::Mount {
                partition: "Harddisk4Partition2".into(),
                mount: false,
            },
            r#"{"kind":"mount","partition":"Harddisk4Partition2","mount":false}"#,
        ),
        (Task::ResumeMove, r#"{"kind":"resumeMove"}"#),
        (Task::DiscardMove, r#"{"kind":"discardMove"}"#),
        (Task::Eject, r#"{"kind":"eject"}"#),
    ] {
        let req = format!(
            r#"{{"version":1,"disks":["PhysicalDrive4"],"imagesOnly":true,"operations":[],"task":{json}}}"#
        );
        let parsed: Request = serde_json::from_str(&req).unwrap();
        assert_eq!(parsed.task, task);
        let kind = json.split('"').nth(3).unwrap();
        assert!(
            script.contains(&format!("kind = '{kind}'")),
            "{kind} not tested"
        );
    }
    for needed in [
        "fs = 'hfsPlus'",
        "7c3457ef",
        "FUSABIT_TEST_MOVE_DELAY_MS",
        "Mount-DiskImage",
        "kind = 'repair'",
    ] {
        assert!(script.contains(needed), "{needed}");
    }
}
