//! A `LocalBackend` that records, in call order, each store listing, each
//! log read, each append and each session creation, for tests that need to
//! see what an advance read and in what order it wrote.
//!
//! Include it from a test file with
//!
//! ```ignore
//! #[path = "support/counting_backend.rs"]
//! mod counting_backend;
//! ```
//!
//! Every method delegates to the wrapped `LocalBackend`, so the wrapper
//! behaves as that store does apart from the recording.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use koto::engine::types::{Event, EventPayload, SessionStoreIdentity, StateFileHeader};
use koto::session::local::LocalBackend;
use koto::session::{SessionBackend, SessionError, SessionInfo, SessionLock};

/// One recorded store call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// `list()`: a listing of the whole store.
    List,
    /// `read_events(id)`.
    ReadEvents(String),
    /// `append_event(id, payload)`, with the payload's event type.
    Append(String, String),
    /// `init_state_file(id, ..)`: the session was created.
    Init(String),
}

pub struct CountingBackend {
    inner: LocalBackend,
    calls: Mutex<Vec<Call>>,
}

impl CountingBackend {
    /// A store on `base`, as `LocalBackend::with_base_dir` makes it.
    pub fn new(base: &Path) -> Self {
        CountingBackend {
            inner: LocalBackend::with_base_dir(base.to_path_buf()),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// Every recorded call, in order.
    pub fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    /// How many times the store was listed.
    pub fn list_count(&self) -> usize {
        self.calls()
            .iter()
            .filter(|c| matches!(c, Call::List))
            .count()
    }

    /// Forget what was recorded so far.
    pub fn reset(&self) {
        self.calls.lock().unwrap().clear();
    }

    fn record(&self, call: Call) {
        self.calls.lock().unwrap().push(call);
    }
}

impl SessionBackend for CountingBackend {
    fn create(&self, id: &str) -> anyhow::Result<PathBuf> {
        self.inner.create(id)
    }

    fn session_dir(&self, id: &str) -> PathBuf {
        self.inner.session_dir(id)
    }

    fn exists(&self, id: &str) -> bool {
        self.inner.exists(id)
    }

    fn cleanup(&self, id: &str) -> anyhow::Result<()> {
        self.inner.cleanup(id)
    }

    fn list(&self) -> anyhow::Result<Vec<SessionInfo>> {
        self.record(Call::List);
        self.inner.list()
    }

    fn append_header(&self, id: &str, header: &StateFileHeader) -> anyhow::Result<()> {
        self.inner.append_header(id, header)
    }

    fn append_event(
        &self,
        id: &str,
        payload: &EventPayload,
        timestamp: &str,
    ) -> anyhow::Result<()> {
        self.record(Call::Append(
            id.to_string(),
            payload.type_name().to_string(),
        ));
        self.inner.append_event(id, payload, timestamp)
    }

    fn read_events(&self, id: &str) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
        self.record(Call::ReadEvents(id.to_string()));
        self.inner.read_events(id)
    }

    fn read_events_local(&self, id: &str) -> anyhow::Result<(StateFileHeader, Vec<Event>)> {
        self.inner.read_events_local(id)
    }

    fn rewrite_header(
        &self,
        id: &str,
        f: &dyn Fn(StateFileHeader) -> StateFileHeader,
    ) -> anyhow::Result<()> {
        self.inner.rewrite_header(id, f)
    }

    fn count_unreadable(&self) -> usize {
        self.inner.count_unreadable()
    }

    fn store_identity(&self) -> Option<SessionStoreIdentity> {
        self.inner.store_identity()
    }

    fn read_header(&self, id: &str) -> anyhow::Result<StateFileHeader> {
        self.inner.read_header(id)
    }

    fn init_state_file(
        &self,
        id: &str,
        header: StateFileHeader,
        initial_events: Vec<Event>,
    ) -> Result<(), SessionError> {
        self.record(Call::Init(id.to_string()));
        self.inner.init_state_file(id, header, initial_events)
    }

    fn ensure_pushed(&self, id: &str) -> Result<(), SessionError> {
        self.inner.ensure_pushed(id)
    }

    fn relocate(&self, from: &str, to: &str) -> anyhow::Result<()> {
        self.inner.relocate(from, to)
    }

    fn lock_state_file(&self, id: &str) -> Result<SessionLock, SessionError> {
        self.inner.lock_state_file(id)
    }
}
