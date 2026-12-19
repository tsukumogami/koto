//! An unfenced continues relation, written in-process on the local backend.
//!
//! koto records a continues relation only through `koto init --continues
//! PRED --supersede`, which also fences the predecessor. A test about a
//! reader that must cope with a relation whose predecessor is still open
//! (an older koto wrote those, and old stores keep them) builds one here,
//! with the same library calls the command uses: the relation key and its
//! back-reference in the successor's context, then the local
//! continued-by pointer.
//!
//! Include it with
//!
//! ```ignore
//! #[path = "support/continues_fixture.rs"]
//! mod continues_fixture;
//! ```
#![allow(dead_code)]

use std::path::Path;

use koto::session::continued_by;
use koto::session::links::{self, ContinuesHints, LinkHints};
use koto::session::local::LocalBackend;

/// Record that `successor` continues `pred`, both sessions in the local
/// store at `base` (the directory holding one directory per session, as
/// `koto session dir --json` reports it), without fencing `pred`.
pub fn link_unfenced(base: &Path, successor: &str, pred: &str) {
    let backend = LocalBackend::with_base_dir(base.to_path_buf());
    let holder = LinkHints::for_peer(&backend, successor);
    let hints = ContinuesHints {
        peer: LinkHints::for_peer(&backend, pred),
        prefix: None,
        holder_session_id: holder.session_id,
        holder_prefix: None,
    };
    links::write_continues(&backend, successor, pred, &hints)
        .unwrap_or_else(|e| panic!("continues {successor} -> {pred}: {e:#}"));
    continued_by::record(base, successor, pred);
}
