/*
    MIRASET PATCH #9 (not upstream): purpose-bound validator signing.
    Licensed under the Apache License, Version 2.0, like the rest of this crate.
*/

//! Purpose-bound signing for validator messages (MIRASET TODO 8.3.4, key custody D1).
//!
//! Upstream signed raw bytes with an in-process [`SigningKey`]. Every signature the replica
//! produces now goes through a [`ValidatorSigner`] as a typed [`SignRequest`], so a signer can
//! see *what* it signs: it can apply slashing protection before a phase-vote signature exists,
//! and it never signs arbitrary bytes for the node.
//!
//! [`SignRequest::signing_bytes`] reproduces the exact borsh encodings upstream signed.
//!
//! MIRASET PATCH #24: validators sign with the hybrid Ed25519 + ML-DSA-65 scheme (vault ADR-0018
//! item 5) over [`validator_signing_message`] of those bytes. ML-DSA signs in hedged mode, so
//! signing the same request twice gives two different, equally valid signatures.

use std::fmt;

use borsh::BorshSerialize;

use crate::types::crypto_primitives::validator_signing_message;
use crate::types::hybrid_signature::{PqPublicKey, PqSigningKey};

use crate::hotstuff::types::Phase;
use crate::types::data_types::{BlockHeight, ChainID, CryptoHash, SignatureBytes, ViewNumber};

/// Everything a replica signs.
#[derive(Clone, PartialEq, Eq)]
pub enum SignRequest {
    /// A HotStuff phase vote: the safety-critical signature (at most one per view).
    ///
    /// `justify_view` and `locked_view` are **context, not signed content** (MIRASET TODO 8.5.2):
    /// the view of the certificate the vote builds on (the proposed block's `justify`, or the
    /// nudge's `justify`) and the replica's locked certificate view after processing it. A signer
    /// can keep its own durable lock floor from them and refuse a vote whose `justify_view` is
    /// below a lock it held before, even if the chain database (and with it the replica's lock)
    /// was wiped or restored.
    PhaseVote {
        chain_id: ChainID,
        view: ViewNumber,
        block: CryptoHash,
        phase: Phase,
        justify_view: ViewNumber,
        locked_view: ViewNumber,
    },
    /// A pacemaker timeout vote. It cannot equivocate; re-signing gives a different but equally
    /// valid signature (hedged ML-DSA).
    TimeoutVote { chain_id: ChainID, view: ViewNumber },
    /// A block sync server's advertisement of its highest committed height.
    AdvertiseBlock {
        chain_id: ChainID,
        highest_committed_block_height: BlockHeight,
    },
    /// MIRASET (TODO 8.4.1, transport-identity proposal T2): the validator attests the X25519
    /// static key of its Noise transport session until `not_after` (Unix seconds), so an
    /// attestation leaked from a compromised node expires instead of impersonating the
    /// validator's transport indefinitely. Domain-separated signing bytes
    /// ([`TRANSPORT_IDENTITY_DOMAIN`]); never equal to any consensus signature.
    TransportIdentity {
        chain_id: ChainID,
        noise_static_pubkey: [u8; 32],
        not_after: u64,
    },
}

/// Domain prefix of [`SignRequest::TransportIdentity`] signing bytes.
pub const TRANSPORT_IDENTITY_DOMAIN: &[u8] = b"MIRASET:P2P-ID:v1";

/// MIRASET PATCH #24: domain prefix of block advertisement signing bytes. Upstream signed
/// `(chain_id, height)`, the same 16 bytes as a timeout vote's `(chain_id, view)`, so an
/// advertisement for height H was also a timeout vote for view H.
pub const ADVERTISE_BLOCK_DOMAIN: &[u8] = b"MIRASET:ADVERTISE-BLOCK:v1";

/// The signing bytes of a block advertisement: [`ADVERTISE_BLOCK_DOMAIN`] ‖ Borsh
/// `(chain_id, highest_committed_block_height)`.
pub fn advertise_block_signing_bytes(chain_id: ChainID, height: BlockHeight) -> Vec<u8> {
    let mut bytes = ADVERTISE_BLOCK_DOMAIN.to_vec();
    bytes.extend_from_slice(
        &(chain_id, height)
            .try_to_vec()
            .expect("borsh encoding of fixed-size values cannot fail"),
    );
    bytes
}

impl SignRequest {
    /// The bytes that are signed, identical to upstream `hotstuff_rs` 0.4.0 except for block
    /// advertisements (domain-separated, MIRASET PATCH #24) and transport identities (patch #14).
    pub fn signing_bytes(&self) -> Vec<u8> {
        let encoded = match self {
            SignRequest::PhaseVote {
                chain_id,
                view,
                block,
                phase,
                ..
            } => (*chain_id, *view, *block, *phase).try_to_vec(),
            SignRequest::TimeoutVote { chain_id, view } => (*chain_id, *view).try_to_vec(),
            SignRequest::AdvertiseBlock {
                chain_id,
                highest_committed_block_height,
            } => Ok(advertise_block_signing_bytes(
                *chain_id,
                *highest_committed_block_height,
            )),
            SignRequest::TransportIdentity {
                chain_id,
                noise_static_pubkey,
                not_after,
            } => {
                let mut bytes = TRANSPORT_IDENTITY_DOMAIN.to_vec();
                bytes.extend_from_slice(&chain_id.int().to_be_bytes());
                bytes.extend_from_slice(noise_static_pubkey);
                bytes.extend_from_slice(&not_after.to_be_bytes());
                Ok(bytes)
            }
        };
        encoded.expect("borsh encoding of fixed-size values cannot fail")
    }

    /// Chain the request is for.
    pub fn chain_id(&self) -> ChainID {
        match self {
            SignRequest::PhaseVote { chain_id, .. }
            | SignRequest::TimeoutVote { chain_id, .. }
            | SignRequest::AdvertiseBlock { chain_id, .. }
            | SignRequest::TransportIdentity { chain_id, .. } => *chain_id,
        }
    }
}

/// Why a signature was not produced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignError {
    /// The signer declined on purpose (e.g. slashing protection). The replica skips the message
    /// and keeps running.
    Refused(String),
    /// The signer could not decide or sign (storage, transport, key failure). The replica
    /// treats this as fatal.
    Failed(String),
}

impl fmt::Display for SignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SignError::Refused(reason) => write!(f, "signer refused: {reason}"),
            SignError::Failed(reason) => write!(f, "signer failed: {reason}"),
        }
    }
}

impl std::error::Error for SignError {}

/// A validator's signing authority.
pub trait ValidatorSigner: Send + Sync {
    /// The validator's hybrid public key. Must not change for the lifetime of the signer. Its
    /// Ed25519 component ([`PqPublicKey::validator_id`]) is the validator's identity.
    fn public_key(&self) -> PqPublicKey;

    /// Sign `request`, or explain why not.
    fn sign(&self, request: &SignRequest) -> Result<SignatureBytes, SignError>;
}

/// In-process signer holding the secret key (zeroized on drop).
pub struct LocalKeySigner(PqSigningKey);

impl LocalKeySigner {
    pub fn new(key: PqSigningKey) -> Self {
        Self(key)
    }
}

impl ValidatorSigner for LocalKeySigner {
    fn public_key(&self) -> PqPublicKey {
        self.0.public_key().clone()
    }

    fn sign(&self, request: &SignRequest) -> Result<SignatureBytes, SignError> {
        Ok(SignatureBytes::new(self.0.sign(
            &validator_signing_message(&request.signing_bytes()),
        )))
    }
}

#[cfg(test)]
#[path = "signer_tests.rs"]
mod tests;
