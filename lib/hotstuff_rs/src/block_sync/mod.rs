//! Subprotocol that "catches-up" the local block tree in case the replica misses out on messages.

pub mod messages;

pub(crate) mod client;

/// MIRASET PATCH #26: proofs for blocks whose certificate signatures were pruned.
pub(crate) mod certificate_proof;

pub(crate) mod server;
