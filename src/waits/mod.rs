//! Declared waits on koto's side: the checks an item passes before koto
//! records it. The wait model and the read live in the reader crate,
//! `koto_session_reader::waits`.

pub mod validate;
