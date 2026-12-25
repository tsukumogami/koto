//! The koto root: the directory every path koto keeps for itself lives under.
//!
//! koto builds its sessions directory (`<root>/sessions`), its request
//! store, its user config and the rest from this root, and a program that
//! reads koto's store finds it the same way, through
//! [`crate::source::sessions_dir`]. `KOTO_HOME` moves the root; unset or
//! empty, the root is `~/.koto`. [`template_cache_dir`] finds koto's
//! compiled-template cache, which `KOTO_HOME` moves too.
//!
//! This is the one place the crate asks for the user's home directory. The
//! crate's `clippy.toml` bans the home-directory lookup everywhere, and the
//! single call below carries the crate's second sanctioned `#[allow]` (the
//! first is `fs_read.rs`); `scripts/check-reader-readonly.sh` checks that
//! this file holds exactly that one allow, on that one call.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The variable that sets the koto root.
pub const KOTO_HOME_ENV: &str = "KOTO_HOME";

/// What a caller says when the root can't be resolved, naming both ways the
/// root is found.
pub const KOTO_ROOT_UNRESOLVED: &str = "could not determine the koto root: KOTO_HOME is unset and there is no home directory, or KOTO_HOME is relative and the current directory can't be read";

/// The koto root rule, apart from the process environment.
///
/// `koto_home` is the value of `KOTO_HOME`, `home` the user's home
/// directory and `cwd` the current directory. A non-empty `KOTO_HOME` is
/// the root, taken against `cwd` when it is relative; an empty one counts
/// as unset, and the root is then `<home>/.koto`. `None` when neither gives
/// a root: `KOTO_HOME` unset with no home directory, or relative with no
/// current directory.
pub fn resolve_koto_root(
    koto_home: Option<OsString>,
    home: Option<PathBuf>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    match koto_home {
        Some(v) if !v.is_empty() => {
            let p = PathBuf::from(v);
            if p.is_absolute() {
                Some(p)
            } else {
                cwd.map(|c| c.join(p))
            }
        }
        _ => home.map(|h| h.join(".koto")),
    }
}

/// The koto root of this process: [`resolve_koto_root`] over `KOTO_HOME`,
/// the user's home directory and the current directory.
///
/// A relative `KOTO_HOME` is taken against the current directory of each
/// process, so two runs from different directories resolve different roots.
/// `None` when the root can't be resolved; [`KOTO_ROOT_UNRESOLVED`] says why.
pub fn koto_root() -> Option<PathBuf> {
    #[allow(clippy::disallowed_methods)]
    let home = dirs::home_dir();
    resolve_koto_root(
        std::env::var_os(KOTO_HOME_ENV),
        home,
        std::env::current_dir().ok().as_deref(),
    )
}

/// koto's compiled-template cache rule, apart from the process environment.
///
/// `koto_home`, `xdg_cache_home` and `home` are the values of `KOTO_HOME`,
/// `XDG_CACHE_HOME` and `HOME`, and `cwd` the current directory. A
/// non-empty `KOTO_HOME` puts the cache at `<koto root>/cache`; otherwise it
/// is `$XDG_CACHE_HOME/koto`, else `$HOME/.cache/koto`, with `/tmp` for a
/// missing `HOME`, as koto's own `cache_dir` reads them. `None` only when
/// `KOTO_HOME` is relative and there is no current directory.
pub fn resolve_template_cache_dir(
    koto_home: Option<OsString>,
    xdg_cache_home: Option<OsString>,
    home: Option<OsString>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    if koto_home.as_ref().is_some_and(|v| !v.is_empty()) {
        return resolve_koto_root(koto_home, None, cwd).map(|root| root.join("cache"));
    }
    let base = match xdg_cache_home {
        Some(xdg) => PathBuf::from(xdg),
        None => PathBuf::from(home.unwrap_or_else(|| "/tmp".into())).join(".cache"),
    };
    Some(base.join("koto"))
}

/// The compiled-template cache of this process: [`resolve_template_cache_dir`]
/// over `KOTO_HOME`, `XDG_CACHE_HOME`, `HOME` and the current directory.
pub fn template_cache_dir() -> Option<PathBuf> {
    resolve_template_cache_dir(
        std::env::var_os(KOTO_HOME_ENV),
        std::env::var_os("XDG_CACHE_HOME"),
        std::env::var_os("HOME"),
        std::env::current_dir().ok().as_deref(),
    )
}

/// Every place a koto on this machine caches compiled templates with these
/// variables, or with some of them unset: the one this process uses, the one
/// under the koto root, and the ones without `KOTO_HOME` and without
/// `XDG_CACHE_HOME`. A session started in one of those environments goes on
/// in another, so its template is read from any of them.
pub fn template_cache_dirs() -> Vec<PathBuf> {
    let var = std::env::var_os;
    let cwd = std::env::current_dir().ok();
    let mut dirs: Vec<PathBuf> = [
        (var(KOTO_HOME_ENV), var("XDG_CACHE_HOME")),
        (None, var("XDG_CACHE_HOME")),
        (None, None),
    ]
    .into_iter()
    .filter_map(|(root, xdg)| resolve_template_cache_dir(root, xdg, var("HOME"), cwd.as_deref()))
    .chain(koto_root().map(|root| root.join("cache")))
    .filter(|dir| dir.is_absolute())
    .collect();
    dirs.dedup();
    dirs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_cache_follows_koto_home_then_xdg_then_home() {
        let cwd = Some(Path::new("/w"));
        assert_eq!(
            resolve_template_cache_dir(Some("/k".into()), Some("/x".into()), None, cwd),
            Some(PathBuf::from("/k/cache"))
        );
        assert_eq!(
            resolve_template_cache_dir(Some("k".into()), None, None, cwd),
            Some(PathBuf::from("/w/k/cache"))
        );
        assert_eq!(
            resolve_template_cache_dir(Some(OsString::new()), Some("/x".into()), None, cwd),
            Some(PathBuf::from("/x/koto"))
        );
        assert_eq!(
            resolve_template_cache_dir(None, None, Some("/h".into()), cwd),
            Some(PathBuf::from("/h/.cache/koto"))
        );
        assert_eq!(
            resolve_template_cache_dir(None, None, None, cwd),
            Some(PathBuf::from("/tmp/.cache/koto"))
        );
        assert_eq!(
            resolve_template_cache_dir(Some("k".into()), None, None, None),
            None
        );
    }

    #[test]
    fn unset_is_dot_koto_under_home() {
        assert_eq!(
            resolve_koto_root(None, Some(PathBuf::from("/h")), Some(Path::new("/w"))),
            Some(PathBuf::from("/h/.koto"))
        );
    }

    #[test]
    fn empty_counts_as_unset() {
        assert_eq!(
            resolve_koto_root(Some(OsString::new()), Some(PathBuf::from("/h")), None),
            Some(PathBuf::from("/h/.koto"))
        );
    }

    #[test]
    fn absolute_koto_home_is_the_root() {
        assert_eq!(
            resolve_koto_root(
                Some("/k".into()),
                Some(PathBuf::from("/h")),
                Some(Path::new("/w"))
            ),
            Some(PathBuf::from("/k"))
        );
    }

    #[test]
    fn koto_home_needs_no_home_directory() {
        assert_eq!(
            resolve_koto_root(Some("/k".into()), None, None),
            Some(PathBuf::from("/k"))
        );
    }

    #[test]
    fn relative_koto_home_is_taken_against_the_current_directory() {
        assert_eq!(
            resolve_koto_root(
                Some("k".into()),
                Some(PathBuf::from("/h")),
                Some(Path::new("/w"))
            ),
            Some(PathBuf::from("/w/k"))
        );
        assert_eq!(
            resolve_koto_root(Some("k".into()), Some(PathBuf::from("/h")), None),
            None
        );
    }

    #[test]
    fn no_root_without_either() {
        assert_eq!(resolve_koto_root(None, None, Some(Path::new("/w"))), None);
    }
}
