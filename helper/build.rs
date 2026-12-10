//! - Windows: link the C runtime statically (as Tauri does for the app), so
//!   the installed helper needs no Visual C++ runtime DLL.
//! - Every platform: `FUSABIT_BUILD`, the commit the helper was built from
//!   (`git rev-parse --short=12 HEAD`, "+dirty" when tracked files differ
//!   from it, "unknown" without git), printed at the start of every run.

use std::path::Path;
use std::process::Command;

fn git(args: &[&str], dir: &Path) -> Option<String> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    static_vcruntime::metabuild();

    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
    let dir = Path::new(&manifest);
    let build = match git(&["rev-parse", "--short=12", "HEAD"], dir) {
        Some(hash) if !hash.is_empty() => {
            let dirty = git(&["status", "--porcelain", "--untracked-files=no"], dir)
                .is_some_and(|s| !s.is_empty());
            if dirty {
                format!("{hash}+dirty")
            } else {
                hash
            }
        }
        _ => "unknown".to_string(),
    };
    println!("cargo:rustc-env=FUSABIT_BUILD={build}");

    // Again after a commit, a checkout or a change of the helper itself.
    if let Some(git_dir) = git(&["rev-parse", "--absolute-git-dir"], dir) {
        let g = Path::new(&git_dir);
        for f in ["HEAD", "index"] {
            println!("cargo:rerun-if-changed={}", g.join(f).display());
        }
        if let Some(head) = git(&["symbolic-ref", "-q", "HEAD"], dir) {
            println!("cargo:rerun-if-changed={}", g.join(head).display());
        }
    }
    println!("cargo:rerun-if-changed=src");
    println!("cargo:rerun-if-changed=build.rs");
}
