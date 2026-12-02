//! The paths `build.rs` tells cargo to watch (koto#723).
//!
//! Cargo treats a `rerun-if-changed` path that doesn't exist as always changed,
//! so a watched path missing from the tree reruns the build script, and
//! recompiles koto, on every cargo call. In a linked worktree `.git` is a file,
//! not a directory, so a hard-coded `.git/HEAD` is such a path.
//!
//! Each test compiles `build.rs` on its own with rustc, runs it in a throwaway
//! git repository (or a directory with no git at all), and reads the
//! `cargo:rerun-if-changed=` lines it prints. Nothing touches the checkout the
//! test runs from: every repository is made under a fresh temp directory, with
//! `GIT_CEILING_DIRECTORIES` stopping git from finding an enclosing one.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

// Gives this test process a HOME of its own (tests/test_home_env.rs checks
// every test crate does).
#[path = "support/test_home.rs"]
mod test_home;

/// The compiled build script, built once per test binary.
fn build_script() -> &'static Path {
    static BIN: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    let (_dir, bin) = BIN.get_or_init(|| {
        let dir = tempfile::tempdir().expect("temp dir for the build script");
        let bin = dir.path().join("build-script");
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs");
        let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
        let out = Command::new(rustc)
            .args(["--edition", "2021", "--crate-name", "build_script_build"])
            .arg(&src)
            .arg("-o")
            .arg(&bin)
            .output()
            .expect("run rustc on build.rs");
        assert!(
            out.status.success(),
            "rustc could not compile build.rs:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        (dir, bin)
    });
    bin
}

/// A git command isolated from the host's configuration and from any
/// repository above `ceiling`.
fn git(dir: &Path, ceiling: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args([
            "-c",
            "user.name=koto test",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "tag.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_CEILING_DIRECTORIES", ceiling)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\n{}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

/// What one run of the build script asked cargo to watch.
struct Watched {
    /// `build.rs` itself, which is relative to the package root rather than
    /// to the directory the script ran in.
    build_rs: bool,
    /// Every other watched path, resolved against the directory it ran in.
    paths: Vec<PathBuf>,
}

impl Watched {
    fn missing(&self) -> Vec<&PathBuf> {
        self.paths.iter().filter(|p| !p.exists()).collect()
    }

    fn canonical(&self) -> BTreeSet<PathBuf> {
        self.paths
            .iter()
            .filter_map(|p| p.canonicalize().ok())
            .collect()
    }

    fn assert_all_exist(&self) {
        let missing = self.missing();
        assert!(
            missing.is_empty(),
            "rerun-if-changed paths that don't exist (cargo reruns the build script on every build): {:?}",
            missing
        );
    }

    fn assert_watches(&self, path: &Path) {
        let want = path
            .canonicalize()
            .unwrap_or_else(|e| panic!("{} should exist: {e}", path.display()));
        assert!(
            self.canonical().contains(&want),
            "build.rs should watch {}, watched {:?}",
            want.display(),
            self.paths
        );
    }
}

/// Run the build script in `dir` and collect its rerun-if-changed paths.
fn run_build_script(dir: &Path, ceiling: &Path) -> Watched {
    let out = Command::new(build_script())
        .current_dir(dir)
        .env("CARGO_PKG_VERSION", "0.0.0-test")
        .env("GIT_CEILING_DIRECTORIES", ceiling)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_COMMON_DIR")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .expect("run the compiled build script");
    assert!(
        out.status.success(),
        "build script failed in {}:\n{}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8(out.stdout).expect("build script output is UTF-8");
    let mut build_rs = false;
    let mut paths = Vec::new();
    for line in stdout.lines() {
        let Some(p) = line.strip_prefix("cargo:rerun-if-changed=") else {
            continue;
        };
        if p == "build.rs" {
            build_rs = true;
            continue;
        }
        let p = Path::new(p);
        paths.push(if p.is_absolute() {
            p.to_path_buf()
        } else {
            dir.join(p)
        });
    }
    Watched { build_rs, paths }
}

/// A repository at `<root>/repo` with one commit on `main` and a tag `v0.1.0`.
fn repo_with_commit(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, root, &["init", "-q"]);
    git(
        &repo,
        root,
        &["commit", "-q", "--allow-empty", "-m", "first"],
    );
    git(&repo, root, &["tag", "v0.1.0"]);
    repo
}

#[test]
fn a_linked_worktree_watches_only_paths_that_exist() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let repo = repo_with_commit(&root);
    git(
        &repo,
        &root,
        &["worktree", "add", "-q", "-b", "wt", "../wt"],
    );
    let wt = root.join("wt");

    let watched = run_build_script(&wt, &root);
    watched.assert_all_exist();
    assert!(watched.build_rs, "build.rs should watch itself");
    // A checkout in the worktree moves its own HEAD, a commit moves its
    // branch, and tags live in the common directory.
    watched.assert_watches(&repo.join(".git/worktrees/wt/HEAD"));
    watched.assert_watches(&repo.join(".git/refs/heads/wt"));
    watched.assert_watches(&repo.join(".git/refs/tags"));
}

#[test]
fn a_normal_clone_watches_head_the_branch_and_the_tags() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let repo = repo_with_commit(&root);

    let watched = run_build_script(&repo, &root);
    watched.assert_all_exist();
    assert!(watched.build_rs, "build.rs should watch itself");
    watched.assert_watches(&repo.join(".git/HEAD"));
    watched.assert_watches(&repo.join(".git/refs/heads/main"));
    watched.assert_watches(&repo.join(".git/refs/tags"));

    // Once refs are packed the loose branch file is gone: packed-refs is
    // watched instead, and no missing path is.
    git(&repo, &root, &["pack-refs", "--all"]);
    let watched = run_build_script(&repo, &root);
    watched.assert_all_exist();
    watched.assert_watches(&repo.join(".git/packed-refs"));
}

#[test]
fn a_branch_only_in_packed_refs_is_covered_by_packed_refs() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let repo = repo_with_commit(&root);
    git(&repo, &root, &["pack-refs", "--all"]);
    let loose = repo.join(".git/refs/heads/main");
    assert!(!loose.exists(), "pack-refs --all should remove {loose:?}");

    // The loose branch file is gone, so it isn't watched (it would be a
    // missing path); packed-refs, which now holds the branch, is.
    let watched = run_build_script(&repo, &root);
    watched.assert_all_exist();
    assert!(watched.build_rs, "build.rs should watch itself");
    watched.assert_watches(&repo.join(".git/HEAD"));
    watched.assert_watches(&repo.join(".git/packed-refs"));

    // The first commit after packing writes the loose ref back and leaves
    // HEAD and packed-refs alone. It must land in a watched directory, which
    // cargo scans for files newer than the last run, so the script reruns.
    git(
        &repo,
        &root,
        &["commit", "-q", "--allow-empty", "-m", "after packing"],
    );
    let written = loose
        .canonicalize()
        .expect("the commit should write the loose branch ref");
    let covering: Vec<_> = watched
        .canonical()
        .into_iter()
        .filter(|p| p.is_dir() && written.starts_with(p))
        .collect();
    assert!(
        !covering.is_empty(),
        "the loose ref the first commit after packing writes ({}) is in no watched directory, so that commit wouldn't rerun build.rs; watched {:?}",
        written.display(),
        watched.paths
    );
}

/// Whether a file the next commit writes lies inside a watched directory.
fn in_a_watched_dir(watched: &Watched, written: &Path) -> bool {
    let written = written
        .canonicalize()
        .unwrap_or_else(|e| panic!("{} should exist: {e}", written.display()));
    watched
        .canonical()
        .into_iter()
        .any(|p| p.is_dir() && written.starts_with(&p))
}

#[test]
fn a_packed_nested_branch_watches_the_narrowest_existing_directory() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let repo = repo_with_commit(&root);
    git(&repo, &root, &["checkout", "-q", "-b", "fix/x"]);
    let heads = repo.join(".git/refs/heads");
    let prefix = heads.join("fix");
    let loose = prefix.join("x");

    // Packed, with no other branch under fix/: the prefix directory is gone
    // too (git prunes empty ref directories; remove it if this git didn't),
    // so refs/heads is the narrowest directory that will hold the ref.
    git(&repo, &root, &["pack-refs", "--all"]);
    assert!(!loose.exists(), "pack-refs --all should remove {loose:?}");
    if prefix.exists() {
        std::fs::remove_dir(&prefix).expect("the packed prefix directory is empty");
    }
    let watched = run_build_script(&repo, &root);
    watched.assert_all_exist();
    watched.assert_watches(&heads);
    git(
        &repo,
        &root,
        &["commit", "-q", "--allow-empty", "-m", "after packing"],
    );
    assert!(
        in_a_watched_dir(&watched, &loose),
        "the loose ref the commit writes ({}) is in no watched directory; watched {:?}",
        loose.display(),
        watched.paths
    );

    // Packed again, with another branch loose under fix/: refs/heads/fix
    // exists, and it, not all of refs/heads, is what's watched.
    git(&repo, &root, &["pack-refs", "--all"]);
    assert!(!loose.exists(), "pack-refs --all should remove {loose:?}");
    git(&repo, &root, &["branch", "fix/y"]);
    assert!(prefix.is_dir(), "git branch fix/y should create {prefix:?}");
    let watched = run_build_script(&repo, &root);
    watched.assert_all_exist();
    watched.assert_watches(&prefix);
    let heads_canonical = heads.canonicalize().unwrap();
    assert!(
        !watched.canonical().contains(&heads_canonical),
        "with {} present, refs/heads as a whole shouldn't be watched; watched {:?}",
        prefix.display(),
        watched.paths
    );
    git(
        &repo,
        &root,
        &["commit", "-q", "--allow-empty", "-m", "after packing again"],
    );
    assert!(
        in_a_watched_dir(&watched, &loose),
        "the loose ref the commit writes ({}) is in no watched directory; watched {:?}",
        loose.display(),
        watched.paths
    );
}

#[test]
fn a_detached_head_watches_head_and_no_branch() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let repo = repo_with_commit(&root);
    git(&repo, &root, &["checkout", "-q", "--detach"]);

    let watched = run_build_script(&repo, &root);
    watched.assert_all_exist();
    assert!(watched.build_rs, "build.rs should watch itself");
    watched.assert_watches(&repo.join(".git/HEAD"));
    let heads = repo.join(".git/refs/heads").canonicalize().unwrap();
    let branches: Vec<_> = watched
        .canonical()
        .into_iter()
        .filter(|p| p.starts_with(&heads))
        .collect();
    assert!(
        branches.is_empty(),
        "a detached HEAD has no branch to watch, got {branches:?}"
    );
}

#[test]
fn a_tree_with_no_git_watches_only_build_rs() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path().canonicalize().unwrap();
    let plain = root.join("plain");
    std::fs::create_dir(&plain).unwrap();

    let watched = run_build_script(&plain, &root);
    watched.assert_all_exist();
    assert!(watched.build_rs, "build.rs should watch itself");
    assert!(
        watched.paths.is_empty(),
        "with no git, only build.rs should be watched, got {:?}",
        watched.paths
    );
}
