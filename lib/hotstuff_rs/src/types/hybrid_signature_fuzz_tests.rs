//! MIRASET PATCH #25: seeded mutation fuzzing of the hybrid decoders and verifier (ADR P6).
//! Stable toolchain, so it runs in every `cargo test`. The mutation choices are seeded; the
//! valid signatures they start from are not (signing is hedged), so the properties, not the
//! exact inputs, are reproducible. Coverage-guided fuzzing (`cargo fuzz`) is not set up.
//!
//! Properties: decoding arbitrary bytes never panics and accepts only canonical lengths and
//! tags; a decoded value re-encodes to the same bytes; no mutation of a valid signature, key or
//! message verifies.

use super::*;
use rand::{Rng, SeedableRng};

/// Mutated inputs per property. Each verification costs one Ed25519 check and at most one
/// ML-DSA-65 check, so the whole module stays well under a second with optimised dependencies.
const CASES: usize = 300;

fn rng(seed: u64) -> rand::rngs::StdRng {
    rand::rngs::StdRng::seed_from_u64(seed)
}

/// `valid` with one of: a bit flip, a truncation, an extension, or a random byte string of a
/// nearby length.
fn mutate(rng: &mut impl Rng, valid: &[u8]) -> Vec<u8> {
    let mut bytes = valid.to_vec();
    match rng.gen_range(0, 4) {
        0 => {
            let i = rng.gen_range(0, bytes.len());
            bytes[i] ^= 1 << rng.gen_range(0, 8);
        }
        1 => bytes.truncate(rng.gen_range(0, valid.len())),
        2 => bytes.extend((0..rng.gen_range(1, 8)).map(|_| rng.gen::<u8>())),
        _ => {
            let len = rng.gen_range(0, valid.len() + 8);
            bytes = (0..len).map(|_| rng.gen()).collect();
        }
    }
    bytes
}

#[test]
fn public_key_decoding_never_panics_and_round_trips() {
    let valid = PqSigningKey::from_seed(&[1; SEED_BYTES])
        .public_key()
        .clone();
    let mut rng = rng(1);
    for _ in 0..CASES {
        let bytes = mutate(&mut rng, valid.as_bytes());
        if let Ok(key) = PqPublicKey::from_bytes(&bytes) {
            assert_eq!(bytes.len(), PUBLIC_KEY_BYTES);
            assert_eq!(key.as_bytes(), bytes.as_slice());
            assert_eq!(PqPublicKey::from_hex(&key.to_hex()).unwrap(), key);
        }
        let _ = PqPublicKey::from_hex(&hex::encode(&bytes));
    }
}

#[test]
fn signature_decoding_never_panics_and_round_trips() {
    let valid = PqSigningKey::from_seed(&[2; SEED_BYTES]).sign(b"message");
    let mut rng = rng(2);
    for _ in 0..CASES {
        let bytes = mutate(&mut rng, valid.as_bytes());
        if let Ok(signature) = PqSignature::from_bytes(&bytes) {
            assert_eq!(bytes.len(), SIGNATURE_BYTES);
            assert_eq!(signature.as_bytes(), bytes.as_slice());
        }
        let _ = PqSignature::from_hex(&hex::encode(&bytes));
    }
}

/// Every mutation of the signature, the message or the ML-DSA half of the key is rejected.
#[test]
fn no_mutation_of_a_valid_signature_verifies() {
    let signer = PqSigningKey::from_seed(&[3; SEED_BYTES]);
    let message = b"MIRASET fuzz message".to_vec();
    let valid = signer.sign(&message);
    assert!(signer.public_key().verify(&message, &valid).is_ok());
    let mut rng = rng(3);
    for _ in 0..CASES {
        let mutated = mutate(&mut rng, valid.as_bytes());
        if mutated == valid.as_bytes() {
            continue;
        }
        if let Ok(signature) = PqSignature::from_bytes(&mutated) {
            assert!(signer.public_key().verify(&message, &signature).is_err());
        }

        let other_message = mutate(&mut rng, &message);
        if other_message != message {
            assert!(signer.public_key().verify(&other_message, &valid).is_err());
        }

        // Keep the Ed25519 half (the validator identity) and change the ML-DSA half: the
        // signature must not verify under the spliced key.
        let mut key = signer.public_key().as_bytes().to_vec();
        let i = rng.gen_range(1 + ED25519_PUBLIC_BYTES, PUBLIC_KEY_BYTES);
        key[i] ^= 1 << rng.gen_range(0, 8);
        let spliced = PqPublicKey::from_bytes(&key).expect("only the ML-DSA half changed");
        assert_eq!(spliced.validator_id(), signer.public_key().validator_id());
        assert!(spliced.verify(&message, &valid).is_err());
    }
}

/// Borsh decoding of consensus types that carry hybrid keys and signatures never panics on
/// arbitrary input (peers send these bytes).
#[test]
fn borsh_decoding_of_signature_and_validator_types_never_panics() {
    use crate::types::{
        data_types::{Power, SignatureBytes},
        update_sets::{ValidatorSetUpdates, ValidatorSetUpdatesBytes},
        validator_set::{ValidatorSet, ValidatorSetBytes},
    };
    use borsh::{BorshDeserialize, BorshSerialize};

    let key = PqSigningKey::from_seed(&[4; SEED_BYTES]);
    let signature = SignatureBytes::new(key.sign(b"vote"));
    let mut set = ValidatorSet::new();
    set.put(key.public_key(), Power::new(7));
    let mut updates = ValidatorSetUpdates::new();
    updates.insert(key.public_key().clone(), Power::new(9));
    let seeds = [
        signature.try_to_vec().unwrap(),
        Into::<ValidatorSetBytes>::into(&set).try_to_vec().unwrap(),
        ValidatorSetUpdatesBytes::from(&updates)
            .try_to_vec()
            .unwrap(),
    ];
    let mut rng = rng(4);
    for _ in 0..CASES {
        for valid in &seeds {
            let bytes = mutate(&mut rng, valid);
            let _ = SignatureBytes::try_from_slice(&bytes);
            if let Ok(decoded) = ValidatorSetBytes::try_from_slice(&bytes) {
                let _ = ValidatorSet::try_from(decoded);
            }
            if let Ok(decoded) = ValidatorSetUpdatesBytes::try_from_slice(&bytes) {
                let _ = ValidatorSetUpdates::try_from(decoded);
            }
        }
    }
}
