//! MIRASET PATCH #23: the hybrid Ed25519 + ML-DSA-65 signature scheme (miraset-chain
//! `docs/adr/proposal-post-quantum-signatures.md` P1, P2, P4, P6; vault ADR-0018).
//!
//! One implementation for every signer of the chain: transactions, compute receipts and the
//! governance and coordinator keys (miraset-chain re-exports it as `miraset_chain::crypto`), and
//! validators before production (ADR-0018 item 5). It lives here so the replica can verify
//! validator signatures with the same code.
//!
//! - **Tagged encoding.** A public key is `tag ‖ ed25519_pk (32) ‖ mldsa65_pk (1 952)` and a
//!   signature `tag ‖ ed25519_sig (64) ‖ mldsa65_sig (3 309)`. The only tag accepted today is
//!   [`SigAlg::Ed25519MlDsa65`]. Lengths are fixed per tag and checked before anything is copied.
//! - **AND verification.** Both components must verify over `tag ‖ message`. A bug in one
//!   implementation, or a quantum break of Ed25519, cannot forge alone.
//! - **One seed.** Both secrets come from one 32-byte seed through HKDF-SHA-256 with distinct
//!   labels, so key files keep their 32-byte format.
//! - **Address.** `SHA-256("MIRASET:ADDR:v1" ‖ public key)`, lowercase hex: 64 characters, the
//!   same shape the raw Ed25519 key had.
//! - **One backend.** Every ML-DSA call goes to `libcrux-ml-dsa`'s `portable` instantiation by
//!   name, never to its CPU-dispatching entry points. Every node therefore runs the same code and
//!   accepts exactly the same signatures (ADR §R.3.3), whatever features another crate enables.
//! - **Canonical encodings.** Hex is lowercase only; the Ed25519 part of a key must be the
//!   canonical encoding of a point that is not of small order. One key has one encoding and one
//!   address.
//!
//! Residual risk (review 2026-12-05): `libcrux-ml-dsa` and `hkdf` do not zeroize their internal
//! copies (the HKDF PRK, the ML-DSA seed and per-signature randomness passed by value). The
//! buffers this module owns are zeroized; the rest is left to process hardening (no core dumps).

use ed25519_dalek::Signer as _;
use hkdf::Hkdf;
use libcrux_ml_dsa::ml_dsa_65::{
    portable as mldsa65, MLDSA65Signature, MLDSA65SigningKey, MLDSA65VerificationKey,
};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, Zeroizing};

/// Seed bytes a key is derived from (the content of a key file).
pub const SEED_BYTES: usize = 32;
const ED25519_PUBLIC_BYTES: usize = 32;
const ED25519_SIGNATURE_BYTES: usize = 64;
const MLDSA65_PUBLIC_BYTES: usize = 1952;
const MLDSA65_SIGNATURE_BYTES: usize = 3309;
const MLDSA65_SIGNING_RANDOMNESS: usize = 32;
/// Encoded public key: tag, Ed25519 key, ML-DSA-65 key.
pub const PUBLIC_KEY_BYTES: usize = 1 + ED25519_PUBLIC_BYTES + MLDSA65_PUBLIC_BYTES;
/// Encoded signature: tag, Ed25519 signature, ML-DSA-65 signature.
pub const SIGNATURE_BYTES: usize = 1 + ED25519_SIGNATURE_BYTES + MLDSA65_SIGNATURE_BYTES;
/// Bytes of an address (a hash of the public key).
pub const ADDRESS_BYTES: usize = 32;

const ADDRESS_DOMAIN: &[u8] = b"MIRASET:ADDR:v1";
const ED25519_SEED_LABEL: &[u8] = b"MIRASET:KEY:ed25519:v1";
const MLDSA65_SEED_LABEL: &[u8] = b"MIRASET:KEY:mldsa65:v1";
/// FIPS 204 context string for every app-layer ML-DSA signature.
const MLDSA_CONTEXT: &[u8] = b"MIRASET:PQ:v1";

/// Signature algorithm tags. Values are part of the encoding and never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum SigAlg {
    /// Ed25519 and ML-DSA-65, both of which must verify.
    Ed25519MlDsa65 = 2,
}

impl SigAlg {
    fn from_tag(tag: u8) -> Result<Self, CryptoError> {
        match tag {
            2 => Ok(Self::Ed25519MlDsa65),
            _ => Err(CryptoError::UnknownAlgorithm),
        }
    }
}

/// Why a key or signature was refused. Fixed messages; never contains secret material.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CryptoError {
    #[error("unknown signature algorithm")]
    UnknownAlgorithm,
    #[error("public key has the wrong length")]
    PublicKeyLength,
    #[error("signature has the wrong length")]
    SignatureLength,
    #[error("invalid Ed25519 public key")]
    InvalidEd25519Key,
    #[error("invalid hex")]
    InvalidHex,
    #[error("signature verification failed")]
    VerificationFailed,
}

/// A hybrid public key in its tagged encoding.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct PqPublicKey {
    bytes: Box<[u8; PUBLIC_KEY_BYTES]>,
}

impl std::fmt::Debug for PqPublicKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("PqPublicKey").field(&self.address()).finish()
    }
}

impl PqPublicKey {
    /// Parse a tagged public key. The Ed25519 part must be a valid curve point.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        let tag = *bytes.first().ok_or(CryptoError::PublicKeyLength)?;
        SigAlg::from_tag(tag)?;
        let bytes: [u8; PUBLIC_KEY_BYTES] =
            bytes.try_into().map_err(|_| CryptoError::PublicKeyLength)?;
        let key = Self {
            bytes: Box::new(bytes),
        };
        key.ed25519()?;
        Ok(key)
    }

    /// Parse a hex-encoded tagged public key (the JSON and RPC form).
    pub fn from_hex(hex_key: &str) -> Result<Self, CryptoError> {
        if hex_key.len() != PUBLIC_KEY_BYTES * 2 {
            return Err(CryptoError::PublicKeyLength);
        }
        Self::from_bytes(&decode_lowercase_hex(hex_key)?)
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.as_bytes())
    }

    /// The account address this key controls: lowercase hex of
    /// `SHA-256("MIRASET:ADDR:v1" ‖ encoded key)`.
    pub fn address(&self) -> String {
        hex::encode(address_bytes(self.as_bytes()))
    }

    /// The Ed25519 component, as bytes (for role checks against validator keys).
    pub fn ed25519_bytes(&self) -> [u8; ED25519_PUBLIC_BYTES] {
        let mut ed = [0u8; ED25519_PUBLIC_BYTES];
        ed.copy_from_slice(&self.bytes[1..=ED25519_PUBLIC_BYTES]);
        ed
    }

    /// MIRASET PATCH #24: the validator identity of this key, its Ed25519 component. HotStuff
    /// keys validator sets, votes and peers by it; signatures are still checked against the whole
    /// hybrid key, looked up in the validator set by this identity.
    pub fn validator_id(&self) -> ed25519_dalek::VerifyingKey {
        self.ed25519()
            .expect("a parsed key has a valid Ed25519 component")
    }

    fn ed25519(&self) -> Result<ed25519_dalek::VerifyingKey, CryptoError> {
        let mut ed = [0u8; ED25519_PUBLIC_BYTES];
        ed.copy_from_slice(&self.bytes[1..=ED25519_PUBLIC_BYTES]);
        let key = ed25519_dalek::VerifyingKey::from_bytes(&ed)
            .map_err(|_| CryptoError::InvalidEd25519Key)?;
        // `from_bytes` also accepts a few non-canonical encodings and small-order points: refuse
        // them, so one key has one encoding (one address) and no address is unspendable.
        if key.to_bytes() != ed || key.is_weak() {
            return Err(CryptoError::InvalidEd25519Key);
        }
        Ok(key)
    }

    fn mldsa65(&self) -> MLDSA65VerificationKey {
        let mut ml = [0u8; MLDSA65_PUBLIC_BYTES];
        ml.copy_from_slice(&self.bytes[1 + ED25519_PUBLIC_BYTES..]);
        MLDSA65VerificationKey::new(ml)
    }

    /// Verify `signature` over `message`: both components must verify over `tag ‖ message`.
    pub fn verify(&self, message: &[u8], signature: &PqSignature) -> Result<(), CryptoError> {
        if self.bytes[0] != signature.bytes[0] {
            return Err(CryptoError::VerificationFailed);
        }
        let tagged = tagged_message(self.bytes[0], message);
        let mut ed_sig = [0u8; ED25519_SIGNATURE_BYTES];
        ed_sig.copy_from_slice(&signature.bytes[1..=ED25519_SIGNATURE_BYTES]);
        let Ok(ed_key) = self.ed25519() else {
            return Err(CryptoError::VerificationFailed);
        };
        // AND verification: a failed Ed25519 half settles the result, so the much costlier
        // ML-DSA check is skipped (MIRASET PATCH #24: unauthenticated handshakes and forged votes
        // must not cost an ML-DSA verification each). Inputs are public; no timing secret.
        if ed_key
            .verify_strict(&tagged, &ed25519_dalek::Signature::from_bytes(&ed_sig))
            .is_err()
        {
            return Err(CryptoError::VerificationFailed);
        }
        let mut ml_sig = [0u8; MLDSA65_SIGNATURE_BYTES];
        ml_sig.copy_from_slice(&signature.bytes[1 + ED25519_SIGNATURE_BYTES..]);
        let ml_ok = mldsa65::verify(
            &self.mldsa65(),
            &tagged,
            MLDSA_CONTEXT,
            &MLDSA65Signature::new(ml_sig),
        )
        .is_ok();
        if ml_ok {
            Ok(())
        } else {
            Err(CryptoError::VerificationFailed)
        }
    }
}

/// A hybrid signature in its tagged encoding.
#[derive(Clone, PartialEq, Eq)]
pub struct PqSignature {
    bytes: Box<[u8; SIGNATURE_BYTES]>,
}

impl std::fmt::Debug for PqSignature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PqSignature(..)")
    }
}

impl PqSignature {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, CryptoError> {
        let tag = *bytes.first().ok_or(CryptoError::SignatureLength)?;
        SigAlg::from_tag(tag)?;
        let bytes: [u8; SIGNATURE_BYTES] =
            bytes.try_into().map_err(|_| CryptoError::SignatureLength)?;
        Ok(Self {
            bytes: Box::new(bytes),
        })
    }

    pub fn from_hex(hex_sig: &str) -> Result<Self, CryptoError> {
        if hex_sig.len() != SIGNATURE_BYTES * 2 {
            return Err(CryptoError::SignatureLength);
        }
        Self::from_bytes(&decode_lowercase_hex(hex_sig)?)
    }

    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.as_bytes())
    }
}

/// A hybrid signing key, derived from a 32-byte seed. Secrets are zeroized on drop and never
/// printed.
pub struct PqSigningKey {
    ed25519: ed25519_dalek::SigningKey,
    /// Boxed so the 4 032-byte secret is never moved (and copied) after it is generated.
    mldsa65: Box<MLDSA65SigningKey>,
    public: PqPublicKey,
}

impl std::fmt::Debug for PqSigningKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PqSigningKey")
            .field("address", &self.public.address())
            .finish_non_exhaustive()
    }
}

impl Clone for PqSigningKey {
    /// A second copy of the secrets, zeroized on its own drop.
    fn clone(&self) -> Self {
        let mut mldsa65 = Box::new(MLDSA65SigningKey::zero());
        mldsa65
            .as_ref_mut()
            .copy_from_slice(self.mldsa65.as_slice());
        Self {
            ed25519: self.ed25519.clone(),
            mldsa65,
            public: self.public.clone(),
        }
    }
}

impl Drop for PqSigningKey {
    fn drop(&mut self) {
        // `ed25519_dalek::SigningKey` zeroizes itself; the ML-DSA key is a plain array.
        self.mldsa65.as_ref_mut().zeroize();
    }
}

impl PqSigningKey {
    /// Derive both secrets from `seed` (HKDF-SHA-256, one label per algorithm).
    pub fn from_seed(seed: &[u8; SEED_BYTES]) -> Self {
        let hkdf = Hkdf::<Sha256>::new(None, seed);
        let mut ed_seed = Zeroizing::new([0u8; SEED_BYTES]);
        let mut ml_seed = Zeroizing::new([0u8; SEED_BYTES]);
        // 32 bytes is far below HKDF-SHA-256's 8 160-byte limit, so expansion cannot fail.
        hkdf.expand(ED25519_SEED_LABEL, ed_seed.as_mut_slice())
            .expect("HKDF output length is valid");
        hkdf.expand(MLDSA65_SEED_LABEL, ml_seed.as_mut_slice())
            .expect("HKDF output length is valid");
        let ed25519 = ed25519_dalek::SigningKey::from_bytes(&ed_seed);
        let mut mldsa65 = Box::new(MLDSA65SigningKey::zero());
        let mut verification_key = [0u8; MLDSA65_PUBLIC_BYTES];
        mldsa65::generate_key_pair_mut(*ml_seed, mldsa65.as_ref_mut(), &mut verification_key);
        let mut public = [0u8; PUBLIC_KEY_BYTES];
        public[0] = SigAlg::Ed25519MlDsa65 as u8;
        public[1..=ED25519_PUBLIC_BYTES].copy_from_slice(ed25519.verifying_key().as_bytes());
        public[1 + ED25519_PUBLIC_BYTES..].copy_from_slice(&verification_key);
        Self {
            ed25519,
            mldsa65,
            public: PqPublicKey {
                bytes: Box::new(public),
            },
        }
    }

    /// A key from a fresh random seed.
    pub fn generate() -> Self {
        Self::from_seed(&random_seed())
    }

    pub fn public_key(&self) -> &PqPublicKey {
        &self.public
    }

    pub fn address(&self) -> String {
        self.public.address()
    }

    /// Sign `message`. ML-DSA signs in hedged mode (fresh randomness per signature).
    pub fn sign(&self, message: &[u8]) -> PqSignature {
        let tag = SigAlg::Ed25519MlDsa65 as u8;
        let tagged = tagged_message(tag, message);
        let ed_sig = self.ed25519.sign(&tagged);
        let mut randomness = Zeroizing::new([0u8; MLDSA65_SIGNING_RANDOMNESS]);
        OsRng.fill_bytes(randomness.as_mut_slice());
        // Errors only when the context exceeds 255 bytes or rejection sampling exhausts its
        // bound (probability below 2^-128 per FIPS 204); neither is reachable with our inputs.
        let ml_sig = mldsa65::sign(&self.mldsa65, &tagged, MLDSA_CONTEXT, *randomness)
            .expect("ML-DSA-65 signing with a fixed short context does not fail");
        let mut bytes = [0u8; SIGNATURE_BYTES];
        bytes[0] = tag;
        bytes[1..=ED25519_SIGNATURE_BYTES].copy_from_slice(&ed_sig.to_bytes());
        bytes[1 + ED25519_SIGNATURE_BYTES..].copy_from_slice(ml_sig.as_slice());
        PqSignature {
            bytes: Box::new(bytes),
        }
    }
}

/// A fresh random seed for a new key.
pub fn random_seed() -> Zeroizing<[u8; SEED_BYTES]> {
    let mut seed = Zeroizing::new([0u8; SEED_BYTES]);
    OsRng.fill_bytes(seed.as_mut_slice());
    seed
}

fn address_bytes(public_key: &[u8]) -> [u8; ADDRESS_BYTES] {
    let mut hasher = Sha256::new();
    hasher.update(ADDRESS_DOMAIN);
    hasher.update(public_key);
    hasher.finalize().into()
}

/// Decode hex that must be lowercase: an uppercase spelling of the same bytes is refused, so a
/// string-keyed map never sees two spellings of one key or signature.
fn decode_lowercase_hex(text: &str) -> Result<Vec<u8>, CryptoError> {
    if !text
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(CryptoError::InvalidHex);
    }
    hex::decode(text).map_err(|_| CryptoError::InvalidHex)
}

fn tagged_message(tag: u8, message: &[u8]) -> Vec<u8> {
    let mut tagged = Vec::with_capacity(1 + message.len());
    tagged.push(tag);
    tagged.extend_from_slice(message);
    tagged
}

#[cfg(test)]
#[path = "hybrid_signature_tests.rs"]
mod tests;

// MIRASET PATCH #25: external known-answer vectors and seeded mutation fuzzing.
#[cfg(test)]
#[path = "hybrid_signature_vector_tests.rs"]
mod vector_tests;

#[cfg(test)]
#[path = "hybrid_signature_fuzz_tests.rs"]
mod fuzz_tests;

// MIRASET PATCH #27: known-answer vectors for the hybrid construction.
#[cfg(test)]
#[path = "hybrid_signature_kat_tests.rs"]
mod kat_tests;
