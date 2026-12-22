//! Network identity (network-binding proposal, approved 2026-11-29).
//!
//! A `chain_id` is a number the operator picks, so two networks can share one. The network id
//! commits to everything that makes a network distinct: the chain id, a random per-launch
//! salt, the genesis validator set and the genesis application state. Transactions, receipts
//! and the transport handshake bind the network id, so nothing signed for one network is valid
//! on another, even when both reuse the chain id, the keys and the genesis template.

use crate::crypto::PqPublicKey;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use std::fmt;

/// Domain of the network id hash. v2 (2026-12-22): epochs settle behind the next one and amounts
/// are base units. The same genesis file names another network than before, so nodes of the old
/// rules fail the transport handshake instead of joining and disagreeing on the first close.
pub const DOMAIN_NETWORK_V2: &[u8] = b"MIRASET:NETWORK:v2";
/// Domain of the validator set digest inside the network id.
pub const DOMAIN_VALIDATORS_V2: &[u8] = b"MIRASET:VALIDATORS:v2";

/// 32-byte network identifier; see the module docs.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct NetworkId([u8; 32]);

impl NetworkId {
    /// `SHA-256(MIRASET:NETWORK:v2 ‖ chain_id (u64 BE) ‖ salt ‖ validator_set_digest ‖
    /// genesis_state_commitment)`. Every input is fixed length, so the encoding is unambiguous.
    pub fn derive(
        chain_id: u64,
        salt: &[u8; 32],
        validators: &[(PqPublicKey, u64)],
        genesis_state_commitment: &[u8; 32],
    ) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(DOMAIN_NETWORK_V2);
        hasher.update(chain_id.to_be_bytes());
        hasher.update(salt);
        hasher.update(validator_set_digest(validators));
        hasher.update(genesis_state_commitment);
        Self(hasher.finalize().into())
    }

    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Parse 64 hex characters.
    pub fn from_hex(text: &str) -> Result<Self, String> {
        parse_hex32(text)
            .map(Self)
            .map_err(|e| format!("invalid network id: {e}"))
    }

    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
}

/// `SHA-256(MIRASET:VALIDATORS:v2 ‖ count (u32 BE) ‖ for each validator sorted by its tagged
/// hybrid public key: key (1 985) ‖ power (u64 BE))`. Order in the genesis file does not
/// matter. v2 (2026-12-06): validators sign with hybrid keys (vault ADR-0018 item 5); v1 hashed
/// 32-byte Ed25519 keys.
pub fn validator_set_digest(validators: &[(PqPublicKey, u64)]) -> [u8; 32] {
    let mut sorted: Vec<(&[u8], u64)> = validators
        .iter()
        .map(|(key, power)| (key.as_bytes(), *power))
        .collect();
    sorted.sort_unstable();
    let count = u32::try_from(sorted.len()).expect("validator count fits in u32");
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_VALIDATORS_V2);
    hasher.update(count.to_be_bytes());
    for (key, power) in &sorted {
        hasher.update(key);
        hasher.update(power.to_be_bytes());
    }
    hasher.finalize().into()
}

/// Parse exactly 32 bytes of hex.
pub fn parse_hex32(text: &str) -> Result<[u8; 32], String> {
    hex::decode(text)
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| "expected 64 hex characters".to_string())
}

impl fmt::Display for NetworkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for NetworkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "NetworkId({})", self.to_hex())
    }
}

impl Serialize for NetworkId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_hex())
    }
}

impl<'de> Deserialize<'de> for NetworkId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::from_hex(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::PqSigningKey;

    fn key(seed: u8) -> PqPublicKey {
        PqSigningKey::from_seed(&[seed; 32]).public_key().clone()
    }

    /// `NetworkId::derive`'s inputs: chain id, salt, validators, genesis state commitment.
    type Inputs = (u64, [u8; 32], Vec<(PqPublicKey, u64)>, [u8; 32]);

    fn base() -> Inputs {
        (7, [1u8; 32], vec![(key(1), 100), (key(2), 100)], [9u8; 32])
    }

    fn id(parts: &Inputs) -> NetworkId {
        NetworkId::derive(parts.0, &parts.1, &parts.2, &parts.3)
    }

    #[test]
    fn test_every_input_changes_the_network_id() {
        let reference = id(&base());
        let mut chain = base();
        chain.0 += 1;
        let mut salt = base();
        salt.1[31] ^= 1;
        let mut validator = base();
        validator.2[1].0 = key(3);
        let mut power = base();
        power.2[0].1 += 1;
        let mut extra = base();
        extra.2.push((key(4), 1));
        let mut state = base();
        state.3[0] ^= 1;
        for (name, other) in [
            ("chain id", chain),
            ("salt", salt),
            ("validator key", validator),
            ("validator power", power),
            ("validator count", extra),
            ("genesis state", state),
        ] {
            assert_ne!(id(&other), reference, "{name} must change the network id");
        }
    }

    #[test]
    fn test_validator_order_does_not_change_the_network_id() {
        let mut reversed = base();
        reversed.2.reverse();
        assert_eq!(id(&reversed), id(&base()));
    }

    /// Golden vectors, hashed independently with Python hashlib over the hybrid key bytes this
    /// crate derives from seeds 1 and 2 (the key derivation itself is covered by the
    /// `hybrid_signature` vectors). Any change here breaks every signature on every network.
    #[test]
    fn test_golden_vectors() {
        let (chain, salt, validators, state) = base();
        assert_eq!(
            hex::encode(validator_set_digest(&validators)),
            "4aa1aa6764a568af7b76eb8f80ee8f90127a10ed7e9729547713e978542521b5"
        );
        assert_eq!(
            NetworkId::derive(chain, &salt, &validators, &state).to_hex(),
            "7f7810c4c4e27eb502461c5c5ced0bb8d2e44e40e9796d539480fc9bcd2f512d"
        );
    }

    #[test]
    fn test_hex_and_serde_round_trip() {
        let original = id(&base());
        assert_eq!(NetworkId::from_hex(&original.to_hex()).unwrap(), original);
        let json = serde_json::to_string(&original).unwrap();
        assert_eq!(json, format!("\"{}\"", original.to_hex()));
        assert_eq!(serde_json::from_str::<NetworkId>(&json).unwrap(), original);
        assert!(NetworkId::from_hex("abcd").is_err());
        assert!(NetworkId::from_hex(&"zz".repeat(32)).is_err());
    }
}
