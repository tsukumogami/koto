//! The stored decision body, as the question rules read it.
//!
//! The types are koto's own, from [`crate::decisions`]: koto re-exports
//! them, so a body this read parses serializes back to the bytes koto
//! wrote, and the seal over a person's answer matches the one koto wrote.

pub use crate::decisions::body::{BasisRef, DecisionBody, Recipient, Target};
pub use crate::decisions::decider::Decider;

pub use crate::decisions::valid_workflow_name;
