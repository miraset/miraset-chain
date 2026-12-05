//! The hybrid Ed25519 + ML-DSA-65 scheme for transactions, compute receipts and the governance
//! and coordinator keys (vault ADR-0018). The implementation is in the vendored `hotstuff_rs`
//! (MIRASET PATCH #23), so validators sign and verify with the same code.

pub use hotstuff_rs::types::hybrid_signature::*;
