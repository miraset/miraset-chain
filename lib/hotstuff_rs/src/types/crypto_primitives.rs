/*
    Copyright © 2024, ParallelChain Lab
    Licensed under the Apache License, Version 2.0: http://www.apache.org/licenses/LICENSE-2.0
*/

//! Cryptographic primitives.
//!
//! The definitions and re-exports in this module provide two categories of cryptographic primitives:
//! 1. **Cryptographic Hashes**: provided by the [`sha2`] crate.
//! 2. **Digital Signatures**: provided by the [`ed25519_dalek`] crate.

use std::sync::Arc;

use super::data_types::SignatureBytes;
use super::hybrid_signature::PqSigningKey;
use super::signer::{LocalKeySigner, SignError, SignRequest, ValidatorSigner};

// re-exports below.
pub use sha2::Digest;
pub use sha2::Sha256 as CryptoHasher;

pub use ed25519_dalek::{Signature, SignatureError, Signer, SigningKey, Verifier, VerifyingKey};

use super::data_types::SignatureBytes as ValidatorSignature;
use super::hybrid_signature::PqPublicKey;

/// MIRASET PATCH #24: prefix of every byte string a validator signs. Validator keys use the same
/// hybrid scheme as accounts; the prefix keeps a validator signature from ever being valid as an
/// account or receipt signature (their domains start with other `MIRASET:` labels) and the
/// reverse.
pub const VALIDATOR_SIGNING_DOMAIN: &[u8] = b"MIRASET:VALIDATOR:v1";

/// The bytes a validator's hybrid key signs for `signing_bytes` (upstream's message bytes).
pub fn validator_signing_message(signing_bytes: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(VALIDATOR_SIGNING_DOMAIN.len() + signing_bytes.len());
    message.extend_from_slice(VALIDATOR_SIGNING_DOMAIN);
    message.extend_from_slice(signing_bytes);
    message
}

/// MIRASET PATCH #24: whether `signature` is `key`'s signature over `signing_bytes`. `key` must
/// come from the validator set, never from the message or its sender.
pub fn verify_validator_signature(
    key: &PqPublicKey,
    signing_bytes: &[u8],
    signature: &ValidatorSignature,
) -> bool {
    key.verify(
        &validator_signing_message(signing_bytes),
        signature.signature(),
    )
    .is_ok()
}

/// MIRASET PATCH #9: the replica's signing handle. Upstream wrapped a [`SigningKey`] and signed
/// raw bytes; it now delegates every signature to a [`ValidatorSigner`] as a typed
/// [`SignRequest`]. There is no raw-bytes signing path.
#[derive(Clone)]
pub(crate) struct Keypair {
    signer: Arc<dyn ValidatorSigner>,
    public: VerifyingKey,
}

impl Keypair {
    /// A `Keypair` backed by an in-process [`LocalKeySigner`].
    pub(crate) fn new(signing_key: PqSigningKey) -> Keypair {
        Self::from_signer(Arc::new(LocalKeySigner::new(signing_key)))
    }

    /// A `Keypair` backed by any [`ValidatorSigner`].
    pub(crate) fn from_signer(signer: Arc<dyn ValidatorSigner>) -> Keypair {
        let public = signer.public_key().validator_id();
        Keypair { signer, public }
    }

    /// Sign a typed request.
    pub(crate) fn sign(&self, request: &SignRequest) -> Result<SignatureBytes, SignError> {
        self.signer.sign(request)
    }

    /// The validator identity of this `Keypair` (the Ed25519 component of its hybrid key).
    pub(crate) fn public(&self) -> VerifyingKey {
        self.public
    }
}
