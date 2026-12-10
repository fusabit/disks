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
