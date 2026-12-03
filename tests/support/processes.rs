//! Finding the processes a test left behind.
//!
//! A test that kills its own `koto` checks that the shells its fixtures
//! started end by themselves; these read `/proc`, so they exist on Linux only.

/// The pids of the processes whose command line names `dir`, the test's own
/// excluded.
#[cfg(target_os = "linux")]
pub fn processes_naming(dir: &std::path::Path) -> Vec<i32> {
    let needle = dir.to_string_lossy().into_owned();
    let me = std::process::id() as i32;
    let mut pids = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<i32>().ok())
        else {
            continue;
        };
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        if pid != me && String::from_utf8_lossy(&cmdline).contains(&needle) {
            pids.push(pid);
        }
    }
    pids
}
