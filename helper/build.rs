//! Windows: link the C runtime statically (as Tauri does for the app), so
//! the installed helper needs no Visual C++ runtime DLL.

fn main() {
    static_vcruntime::metabuild();
}
