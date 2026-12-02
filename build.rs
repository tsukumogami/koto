use std::path::PathBuf;

fn main() {
    // Version from git tags.
    // On an exact tag (v0.2.0): "0.2.0"
    // Ahead of a tag (3 commits after v0.2.0): "0.2.0-dev+abc1234"
    // No tag visible: Cargo.toml's version ("0.2.0" at a release tag,
    // "0.2.1-dev" between releases). A `cargo install --git` checkout and a
    // packaged crate both land here, since neither carries tags.
    let version = git_version();
    println!("cargo:rustc-env=KOTO_VERSION={}", version);

    // Git hash (short, for the commit field)
    let hash = run_git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=KOTO_GIT_HASH={}", hash);

    // Build date
    let date = std::process::Command::new("date")
        .args(["-u", "+%Y-%m-%dT%H:%M:%SZ"])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    println!("cargo:rustc-env=KOTO_BUILD_DATE={}", date);

    emit_rerun_paths();
}

/// Tell cargo to rerun this script when the git state changes: a checkout,
/// a commit or a new tag.
///
/// The paths come from git rather than a hard-coded `.git/`, since in a
/// linked worktree `.git` is a file and the worktree's HEAD and the shared
/// refs live elsewhere. Only paths that exist are emitted: cargo treats a
/// missing `rerun-if-changed` path as always changed, which reruns this
/// script, and recompiles koto, on every build. `build.rs` itself is always
/// watched, so a tree with no git (a source tarball) reruns only when this
/// file changes. Any `rerun-if-changed` line turns off cargo's default scan
/// of the package's files.
fn emit_rerun_paths() {
    println!("cargo:rerun-if-changed=build.rs");

    let mut paths = Vec::new();
    // The worktree's own HEAD: moves on a checkout.
    if let Some(head) = run_git(&["rev-parse", "--git-path", "HEAD"]) {
        paths.push(PathBuf::from(head));
    }
    // The branch HEAD points at: moves on a commit. Absent while the ref is
    // packed, when packed-refs below covers it.
    if let Some(branch) = run_git(&["symbolic-ref", "-q", "HEAD"]) {
        if let Some(path) = run_git(&["rev-parse", "--git-path", &branch]) {
            paths.push(PathBuf::from(path));
        }
    }
    // Tags, loose and packed, shared by every worktree of the repository.
    if let Some(common) = run_git(&["rev-parse", "--git-common-dir"]) {
        let common = PathBuf::from(common);
        paths.push(common.join("refs").join("tags"));
        paths.push(common.join("packed-refs"));
    }

    for path in paths.iter().filter(|p| p.exists()) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

/// Derive a version string from git tags.
fn git_version() -> String {
    let hash = run_git(&["rev-parse", "--short", "HEAD"]).unwrap_or_else(|| "unknown".to_string());

    // Try git describe with tags.
    let describe = run_git(&["describe", "--tags", "--always"]);

    match describe {
        Some(desc) => {
            if let Some(tag) = desc.strip_prefix('v') {
                // Exact tag match: "v0.2.0" -> "0.2.0"
                if !tag.contains('-') {
                    return tag.to_string();
                }
                // Ahead of tag: "v0.2.0-3-gabc1234" -> "0.2.0-dev+abc1234"
                if let Some(base) = tag.split('-').next() {
                    return format!("{}-dev+{}", base, hash);
                }
            }
            // No recognized tag: `describe --always` fell back to the hash.
            package_version()
        }
        None => package_version(),
    }
}

/// The version Cargo.toml declares. The release workflow stamps it at each
/// tag, so it is right for a tagged tree that git cannot see the tag of.
fn package_version() -> String {
    std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "unknown".to_string())
}

/// Run a git command and return trimmed stdout, or None on failure.
fn run_git(args: &[&str]) -> Option<String> {
    std::process::Command::new("git")
        .args(args)
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                Some(o.stdout)
            } else {
                None
            }
        })
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}
