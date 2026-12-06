//! Account key rotation (vault ADR-0021).
//!
//! A transaction to [`ROTATE_KEY_RECIPIENT`] replaces the key registered for its sender. The
//! sender's current key authorizes it through the transaction's normal signature; the new key
//! proves possession by signing [`rotation_proof_bytes`], which binds the network, the address,
//! the transaction's nonce (so a proof is never valid in another rotation) and the new key.
//! The address does not change. Once registered, the new key is the only key that authorizes
//! the address (`crate::core::types::signer_key`).

use serde::{Deserialize, Serialize};

use crate::core::NetworkId;
use crate::core::types::{PROTOCOL_ENCODING_VERSION, Transaction};
use crate::crypto::{PqPublicKey, PqSignature, PqSigningKey};

/// System recipient of a key rotation.
pub const ROTATE_KEY_RECIPIENT: &str = "system:rotate_key";

/// Domain of the new key's proof of possession.
pub const DOMAIN_ROTATE_KEY_V1: &[u8] = b"MIRASET:ROTATE:v1";

/// Payload of a transaction to [`ROTATE_KEY_RECIPIENT`]: the new key and its proof of
/// possession, both lowercase hex.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RotateKeyAction {
    pub new_pubkey: String,
    pub new_key_signature: String,
}

/// Why a rotation is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RotationError {
    #[error("key rotation carries no amount")]
    Amount,
    #[error("malformed key rotation payload")]
    Payload,
    #[error("invalid new public key")]
    NewKey,
    #[error("the new key is the current key")]
    SameKey,
    #[error("the new key's proof of possession does not verify")]
    Proof,
}

/// The bytes the new key signs to prove possession:
/// `MIRASET:ROTATE:v1 ‖ network ‖ len ‖ address ‖ nonce ‖ len ‖ new key`.
pub fn rotation_proof_bytes(
    network: NetworkId,
    address: &str,
    nonce: u64,
    new_key: &PqPublicKey,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(DOMAIN_ROTATE_KEY_V1);
    bytes.extend_from_slice(network.as_bytes());
    write_length_prefixed(&mut bytes, address.as_bytes());
    bytes.extend_from_slice(&nonce.to_be_bytes());
    write_length_prefixed(&mut bytes, new_key.as_bytes());
    bytes
}

fn write_length_prefixed(buf: &mut Vec<u8>, bytes: &[u8]) {
    // Addresses and keys are far below u32::MAX; the cast cannot truncate.
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
}

/// Whether `tx` is a key rotation.
pub fn is_rotation(tx: &Transaction) -> bool {
    tx.recipient == ROTATE_KEY_RECIPIENT
}

/// The key `tx` rotates its sender to, once checked: no amount, a well-formed payload, a new
/// key other than `current`, and a proof of possession for this network, sender and nonce.
/// The transaction's own signature (by `current`) is checked elsewhere, like any other.
pub fn rotation_target(
    tx: &Transaction,
    network: NetworkId,
    current: Option<&PqPublicKey>,
) -> Result<PqPublicKey, RotationError> {
    if tx.amount != 0 {
        return Err(RotationError::Amount);
    }
    let action: RotateKeyAction =
        serde_json::from_slice(&tx.payload).map_err(|_| RotationError::Payload)?;
    let new_key = PqPublicKey::from_hex(&action.new_pubkey).map_err(|_| RotationError::NewKey)?;
    // One spelling per key, as for every key field (`types::decode_hex_field`).
    if action.new_pubkey != new_key.to_hex() {
        return Err(RotationError::NewKey);
    }
    if current.is_some_and(|key| key.as_bytes() == new_key.as_bytes()) {
        return Err(RotationError::SameKey);
    }
    let proof =
        PqSignature::from_hex(&action.new_key_signature).map_err(|_| RotationError::Proof)?;
    new_key
        .verify(
            &rotation_proof_bytes(network, &tx.sender, tx.nonce, &new_key),
            &proof,
        )
        .map_err(|_| RotationError::Proof)?;
    Ok(new_key)
}

impl Transaction {
    /// An unsigned rotation of `sender`'s key to `new_key`, with the new key's proof of
    /// possession for `network`. Sign it with the sender's current key.
    pub fn new_rotate_key(
        sender: impl Into<String>,
        nonce: u64,
        fee: u64,
        new_key: &PqSigningKey,
        network: NetworkId,
    ) -> Self {
        let sender = sender.into();
        let proof = new_key.sign(&rotation_proof_bytes(
            network,
            &sender,
            nonce,
            new_key.public_key(),
        ));
        let action = RotateKeyAction {
            new_pubkey: new_key.public_key().to_hex(),
            new_key_signature: proof.to_hex(),
        };
        Self {
            version: PROTOCOL_ENCODING_VERSION,
            sender,
            nonce,
            recipient: ROTATE_KEY_RECIPIENT.to_string(),
            amount: 0,
            fee,
            // Two strings: serialization cannot fail.
            payload: serde_json::to_vec(&action).unwrap_or_default(),
            pubkey: String::new(),
            signature: String::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NET: NetworkId = NetworkId::from_bytes([3; 32]);
    const OTHER_NET: NetworkId = NetworkId::from_bytes([4; 32]);

    fn key(seed: u8) -> PqSigningKey {
        PqSigningKey::from_seed(&[seed; 32])
    }

    fn rotation(from: &PqSigningKey, to: &PqSigningKey, nonce: u64) -> Transaction {
        let mut tx = Transaction::new_rotate_key(from.address(), nonce, 1, to, NET);
        tx.sign_with(from, NET, true);
        tx
    }

    #[test]
    fn test_a_signed_rotation_names_the_new_key() {
        let (old, new) = (key(1), key(2));
        let tx = rotation(&old, &new, 4);
        assert!(is_rotation(&tx));
        assert!(tx.verify_signature(NET, None).is_ok());
        let target = rotation_target(&tx, NET, Some(old.public_key())).unwrap();
        assert_eq!(target.as_bytes(), new.public_key().as_bytes());
    }

    /// The proof binds network, address, nonce and key: moved to any other, it fails.
    #[test]
    fn test_the_proof_is_bound_to_network_address_nonce_and_key() {
        let (old, new) = (key(1), key(2));
        let tx = rotation(&old, &new, 4);
        assert_eq!(
            rotation_target(&tx, OTHER_NET, None),
            Err(RotationError::Proof)
        );
        let mut replayed = tx.clone();
        replayed.nonce = 5;
        assert_eq!(
            rotation_target(&replayed, NET, None),
            Err(RotationError::Proof)
        );
        let mut elsewhere = tx.clone();
        elsewhere.sender = key(3).address();
        assert_eq!(
            rotation_target(&elsewhere, NET, None),
            Err(RotationError::Proof)
        );
        // A proof by another key for this key.
        let mut action: RotateKeyAction = serde_json::from_slice(&tx.payload).unwrap();
        action.new_key_signature = key(3)
            .sign(&rotation_proof_bytes(
                NET,
                &tx.sender,
                tx.nonce,
                new.public_key(),
            ))
            .to_hex();
        let mut stolen = tx.clone();
        stolen.payload = serde_json::to_vec(&action).unwrap();
        assert_eq!(
            rotation_target(&stolen, NET, None),
            Err(RotationError::Proof)
        );
    }

    #[test]
    fn test_malformed_rotations_are_refused() {
        let (old, new) = (key(1), key(2));
        let tx = rotation(&old, &new, 0);

        let mut with_amount = tx.clone();
        with_amount.amount = 1;
        assert_eq!(
            rotation_target(&with_amount, NET, None),
            Err(RotationError::Amount)
        );
        let mut garbage = tx.clone();
        garbage.payload = b"{}".to_vec();
        assert_eq!(
            rotation_target(&garbage, NET, None),
            Err(RotationError::Payload)
        );
        let mut action: RotateKeyAction = serde_json::from_slice(&tx.payload).unwrap();
        action.new_pubkey = action.new_pubkey.to_uppercase();
        let mut upper = tx.clone();
        upper.payload = serde_json::to_vec(&action).unwrap();
        assert_eq!(
            rotation_target(&upper, NET, None),
            Err(RotationError::NewKey)
        );
        let mut extra: serde_json::Value = serde_json::from_slice(&tx.payload).unwrap();
        extra["more"] = serde_json::json!(1);
        let mut unknown = tx.clone();
        unknown.payload = serde_json::to_vec(&extra).unwrap();
        assert_eq!(
            rotation_target(&unknown, NET, None),
            Err(RotationError::Payload)
        );
        let same = rotation(&old, &old, 0);
        assert_eq!(
            rotation_target(&same, NET, Some(old.public_key())),
            Err(RotationError::SameKey)
        );
    }
}
