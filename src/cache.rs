use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::Context;
use tempfile::Builder;

use crate::template::compile::compile;

/// Return the koto cache directory: `$KOTO_HOME/cache` when `KOTO_HOME` is
/// set, else `$XDG_CACHE_HOME/koto` or `~/.cache/koto`.
///
/// `koto session import` looks here for a session's compiled template by
/// its hash, the file `koto template compile` writes. Under `KOTO_HOME` the
/// cache moves with the rest of the koto root, so a run isolated by that one
/// variable writes nothing into the home directory.
///
/// In unit tests a `test_cache::TestCacheDir` held by the calling thread
/// wins over all of these; outside `cfg(test)` that check doesn't exist.
pub(crate) fn cache_dir() -> PathBuf {
    #[cfg(test)]
    if let Some(dir) = test_cache::current() {
        return dir;
    }
    if let Some(root) = crate::koto_home::koto_home_override() {
        return root.join("cache");
    }
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var_os("HOME").unwrap_or_else(|| "/tmp".into());
            PathBuf::from(home).join(".cache")
        })
        .join("koto")
}

pub use koto_session_reader::cache::sha256_hex;

/// Core cache logic with an explicit output directory.
///
/// The cache key is SHA256 of the compiled JSON. The compiled artifact is
/// written to `<dir>/<sha256>.json` and `(artifact_path, hash)` is returned.
///
/// `dir` is parameterized so callers can target a location other than the
/// global cache. The file-template path uses the global cache (via
/// [`compile_cached`]); the inline (`koto init --from-stdin`) path passes
/// the *session directory* so the compiled artifact becomes durable session
/// state that survives `~/.cache` eviction and session relocation. The
/// content-addressed `hash` is identical regardless of `dir` — only the
/// returned path differs.
pub fn compile_cached_into(
    source_path: &Path,
    dir: &Path,
    strict: bool,
) -> anyhow::Result<(PathBuf, String)> {
    let compiled = compile(source_path, strict)?;
    let json =
        serde_json::to_string_pretty(&compiled).context("failed to serialize compiled template")?;
    let json_bytes = json.as_bytes();

    let hash = sha256_hex(json_bytes);
    let cache_path = dir.join(format!("{}.json", hash));

    if cache_path.exists() {
        return Ok((cache_path, hash));
    }

    // A cache under a KOTO_HOME root may be the first thing written there;
    // create the root private, as a session would.
    if let Some(root) = crate::koto_home::koto_home_override().filter(|r| dir.starts_with(r)) {
        crate::koto_home::ensure_private_root(&root)
            .with_context(|| format!("failed to create the koto root: {}", root.display()))?;
    }
    std::fs::create_dir_all(dir)
        .with_context(|| format!("failed to create cache directory: {}", dir.display()))?;

    // Use a uniquely-named temp file so concurrent compilations of the same
    // template (e.g. parallel integration tests) don't stomp on each other.
    let mut tmp = Builder::new()
        .suffix(".tmp")
        .tempfile_in(dir)
        .with_context(|| format!("failed to create temp file in: {}", dir.display()))?;
    tmp.write_all(json_bytes)
        .context("failed to write to cache temp file")?;

    // persist() atomically renames the temp file to cache_path.
    // POSIX rename replaces the destination atomically, so concurrent writers
    // of the same content are all safe: the last rename wins but every writer
    // produces identical bytes.
    if let Err(e) = tmp.persist(&cache_path) {
        if !cache_path.exists() {
            return Err(anyhow::anyhow!(
                "failed to rename cache file {}: {}",
                cache_path.display(),
                e.error
            ));
        }
        // Another concurrent writer finished first; our temp file was cleaned
        // up by the PersistError drop. The cache file is already in place.
    }

    Ok((cache_path, hash))
}

/// Whether `path` is in a folder koto fills from a bucket: a session's
/// ([`crate::engine::persistence::in_session_folder`]), or the template
/// cache, which `koto session replace --trust-template` adds the bucket's
/// compiled template to. No command starts in one, and no variable a
/// command's environment is built from points into one.
///
/// Nothing else is refused. A recorded path may name any other folder on
/// this machine, such as a checkout, and koto uses it.
pub fn in_bucket_filled_folder(path: &Path) -> bool {
    crate::engine::persistence::in_session_folder(path)
        || crate::engine::persistence::is_inside(path, &cache_dir())
}

/// Compile a template source file with caching.
///
/// The cache key is the SHA256 of the compiled JSON output. On a cache miss,
/// the source is compiled, the result is serialized to JSON, and the SHA256
/// of that JSON is used as both the cache filename and the returned hash.
/// On a cache hit, the cached file is returned without recompilation.
///
/// `strict` controls whether legacy gate behavior (gates with no `gates.*`
/// when-clause references) is rejected (strict=true) or warned (strict=false).
/// Use strict=false for implicit compilation (init, export, next).
///
/// Returns `(cache_path, template_hash)` where `template_hash` is the
/// SHA256 hex of the compiled JSON — suitable for use as `template_hash`
/// in the JSONL init event.
pub fn compile_cached(source_path: &Path, strict: bool) -> anyhow::Result<(PathBuf, String)> {
    compile_cached_into(source_path, &cache_dir(), strict)
}

/// A cache directory of a unit test's own, without touching the process
/// environment.
///
/// `cargo test` runs unit tests on parallel threads of one process. A test
/// that pointed `XDG_CACHE_HOME` at its own directory changed it for every
/// other test too, and the first to end put back a value another test had
/// already replaced (koto#1137). The override here lives in a thread-local,
/// so it belongs to the test that set it. Code under test that reads
/// [`cache_dir`] from a thread it spawned doesn't see it; no compile path
/// does that.
#[cfg(test)]
pub(crate) mod test_cache {
    use std::cell::RefCell;
    use std::path::PathBuf;

    use tempfile::TempDir;

    thread_local! {
        static OVERRIDE: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// The calling thread's override, if a [`TestCacheDir`] is held on it.
    pub(super) fn current() -> Option<PathBuf> {
        OVERRIDE.with(|o| o.borrow().clone())
    }

    /// Points [`super::cache_dir`] at a fresh temporary directory for the
    /// calling thread while it is held, and puts the thread's previous
    /// override back when dropped. The directory is removed on drop.
    pub(crate) struct TestCacheDir {
        tmp: TempDir,
        prev: Option<PathBuf>,
    }

    impl TestCacheDir {
        pub(crate) fn new() -> Self {
            let tmp = TempDir::new().expect("tmp cache");
            let dir = tmp.path().join("koto");
            let prev = OVERRIDE.with(|o| o.borrow_mut().replace(dir));
            Self { tmp, prev }
        }

        /// The directory [`super::cache_dir`] returns while this is held.
        /// It isn't created until something is cached in it.
        pub(crate) fn path(&self) -> PathBuf {
            self.tmp.path().join("koto")
        }
    }

    impl Drop for TestCacheDir {
        fn drop(&mut self) {
            let prev = self.prev.take();
            OVERRIDE.with(|o| *o.borrow_mut() = prev);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn simple_template() -> &'static str {
        r#"---
name: cache-test
version: "1.0"
initial_state: only
states:
  only:
    terminal: true
---

## only

Cache test directive.
"#
    }

    #[test]
    fn sha256_known_vector() {
        let hash = sha256_hex(b"abc");
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn sha256_empty() {
        let hash = sha256_hex(b"");
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn cache_miss_then_hit_skips_recompile() {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(simple_template().as_bytes()).unwrap();

        let cache_tmp = tempfile::tempdir().unwrap();
        let cache_dir = cache_tmp.path().join("koto");

        let (path1, hash1) = compile_cached_into(f.path(), &cache_dir, false).unwrap();
        assert!(path1.exists());
        assert_eq!(hash1.len(), 64);
        assert!(hash1.chars().all(|c| c.is_ascii_hexdigit()));

        let (path2, hash2) = compile_cached_into(f.path(), &cache_dir, false).unwrap();
        assert_eq!(path1, path2);
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn hash_is_sha256_of_compiled_json() {
        let mut f = NamedTempFile::new().unwrap();
        f.write_all(simple_template().as_bytes()).unwrap();

        let cache_tmp = tempfile::tempdir().unwrap();
        let cache_dir = cache_tmp.path().join("koto");

        let (cache_path, hash) = compile_cached_into(f.path(), &cache_dir, false).unwrap();

        let written_bytes = std::fs::read(&cache_path).unwrap();
        let expected = sha256_hex(&written_bytes);
        assert_eq!(hash, expected);
    }

    #[test]
    fn a_test_cache_dir_is_what_cache_dir_returns_until_it_is_dropped() {
        let before = cache_dir();
        let guard = test_cache::TestCacheDir::new();
        assert_eq!(cache_dir(), guard.path());
        assert_ne!(cache_dir(), before);
        drop(guard);
        assert_eq!(
            cache_dir(),
            before,
            "dropping the guard restores the lookup"
        );
    }

    #[test]
    fn an_inner_test_cache_dir_ending_restores_the_outer_one() {
        let outer = test_cache::TestCacheDir::new();
        let inner = test_cache::TestCacheDir::new();
        assert_eq!(cache_dir(), inner.path());
        drop(inner);
        assert_eq!(cache_dir(), outer.path());
    }

    #[test]
    fn a_test_cache_dir_is_not_seen_from_another_thread() {
        let guard = test_cache::TestCacheDir::new();
        let elsewhere = std::thread::spawn(cache_dir).join().expect("thread");
        assert_ne!(elsewhere, guard.path());
    }
}
