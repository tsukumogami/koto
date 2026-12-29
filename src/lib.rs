#[cfg(unix)]
pub mod action;
pub mod buildinfo;
pub mod cache;
pub mod cli;
pub mod config;
pub mod decider;
pub mod decisions;
pub mod discover;
pub mod engine;
pub mod exit;
pub mod export;
pub use koto_session_reader::findings;
#[cfg(unix)]
pub mod gate;
pub(crate) mod home_id;
pub(crate) mod host_env;
pub(crate) mod koto_home;
pub(crate) mod lock_holder;
pub(crate) mod names;
pub mod pool;
pub mod read_deadline;
pub use koto_session_reader::redact;
pub mod session;
pub mod session_view;
pub(crate) mod telemetry;
pub mod template;
pub(crate) mod test_hold;
pub mod transcript;
pub mod waits;
pub mod workflows_surface;

// Unit tests run with a `HOME` of their own, as integration tests do.
#[cfg(test)]
#[path = "../tests/support/test_home.rs"]
mod test_home;

// And without the shell's cloud credentials.
#[cfg(all(test, unix))]
#[path = "../tests/support/lib_cloud_credentials.rs"]
mod lib_cloud_credentials;

// ===== Stage 1 frozen public surface (Issue 19 / Decision 5) =====
//
// The re-exports below pin the canonical paths external Rust consumers
// import against. Breaking changes to these names — renames, removals, or
// type-shape changes — require a 6-week deprecation window and a
// migration tool per `docs/STABILITY.md`. Additive evolution
// (new fields on `StateFileHeader`, new variants on `EventPayload`,
// new error variants on `koto::error::Error`) is permitted in minor
// releases per the rules documented in the stability doc.
//
// The eight types are intentionally re-exported AT `koto::engine::types`
// (not under a separate stability module) so a downstream `use
// koto::engine::types::*;` import is the canonical access pattern.
// `derive_state_from_log` is the one exception: it lives in
// `engine::persistence` but is aliased into `engine::types` via
// `pub use crate::engine::persistence::derive_state_from_log;`
// inside `koto-session-reader/src/engine/types.rs`, the module
// `koto::engine::types` re-exports. The alias decouples the canonical
// export path from the implementation module so a future refactor
// that moves the function does not surface as a change external
// consumers can see.

/// Stage 1 frozen error surface — re-exports
/// [`crate::engine::errors::EngineError`] as `koto::error::Error` per
/// Decision 5.
///
/// The `Error` alias is the canonical name in the public stability
/// contract; the internal `EngineError` shape stays inside the engine
/// module so a future refactor can rename it without breaking
/// downstream consumers. New variants on `Error` are permitted in
/// minor releases per `docs/STABILITY.md`.
pub mod error {
    /// Stage 1 frozen error type for the koto crate's public surface.
    ///
    /// See [`crate::engine::errors::EngineError`] for the underlying
    /// definition. This re-export is the canonical name external
    /// Rust consumers import.
    pub use crate::engine::errors::EngineError as Error;
}
