use super::*;
use ml_dsa::signature::Keypair as _;

fn key(seed: u8) -> PqSigningKey {
    PqSigningKey::from_seed(&[seed; SEED_BYTES])
}

#[test]
fn signature_round_trips_and_verifies() {
    let key = key(1);
    let signature = key.sign(b"hello");
    let parsed = PqSignature::from_hex(&signature.to_hex()).unwrap();
    let public = PqPublicKey::from_hex(&key.public_key().to_hex()).unwrap();
    assert_eq!(public, *key.public_key());
    assert!(public.verify(b"hello", &parsed).is_ok());
}

#[test]
fn keys_are_deterministic_per_seed_and_distinct_across_seeds() {
    assert_eq!(key(1).public_key(), key(1).public_key());
    assert_ne!(key(1).public_key(), key(2).public_key());
}

#[test]
fn address_is_64_lowercase_hex_and_differs_from_the_key() {
    let key = key(3);
    let address = key.address();
    assert_eq!(address.len(), ADDRESS_BYTES * 2);
    assert!(
        address
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    assert!(!key.public_key().to_hex().contains(&address));
}

#[test]
fn wrong_message_or_wrong_key_fails() {
    let signature = key(4).sign(b"pay 10");
    assert_eq!(
        key(4).public_key().verify(b"pay 11", &signature),
        Err(CryptoError::VerificationFailed)
    );
    assert_eq!(
        key(5).public_key().verify(b"pay 10", &signature),
        Err(CryptoError::VerificationFailed)
    );
}

#[test]
fn a_corrupted_ed25519_or_mldsa_component_alone_fails() {
    let key = key(6);
    let signature = key.sign(b"msg");
    for index in [
        1,
        ED25519_SIGNATURE_BYTES,
        1 + ED25519_SIGNATURE_BYTES,
        SIGNATURE_BYTES - 1,
    ] {
        let mut bytes = signature.as_bytes().to_vec();
        bytes[index] ^= 0x01;
        let corrupted = PqSignature::from_bytes(&bytes).unwrap();
        assert_eq!(
            key.public_key().verify(b"msg", &corrupted),
            Err(CryptoError::VerificationFailed),
            "flip at byte {index} must fail"
        );
    }
}

#[test]
fn a_bare_ed25519_signature_over_the_untagged_message_fails() {
    // An Ed25519 signature made without the algorithm tag cannot be reused inside a hybrid one.
    let seed = [7u8; SEED_BYTES];
    let key = PqSigningKey::from_seed(&seed);
    let good = key.sign(b"msg");
    let mut bytes = good.as_bytes().to_vec();
    let untagged = key.ed25519.sign(b"msg");
    bytes[1..=ED25519_SIGNATURE_BYTES].copy_from_slice(&untagged.to_bytes());
    let forged = PqSignature::from_bytes(&bytes).unwrap();
    assert!(key.public_key().verify(b"msg", &forged).is_err());
}

#[test]
fn unknown_tags_and_wrong_lengths_are_refused_before_parsing() {
    let key = key(8);
    let mut public = key.public_key().as_bytes().to_vec();
    public[0] = 1;
    assert_eq!(
        PqPublicKey::from_bytes(&public),
        Err(CryptoError::UnknownAlgorithm)
    );
    assert_eq!(
        PqPublicKey::from_bytes(&key.public_key().as_bytes()[..PUBLIC_KEY_BYTES - 1]),
        Err(CryptoError::PublicKeyLength)
    );
    assert_eq!(
        PqPublicKey::from_bytes(&[]),
        Err(CryptoError::PublicKeyLength)
    );
    let signature = key.sign(b"m");
    let mut sig = signature.as_bytes().to_vec();
    sig.push(0);
    assert_eq!(
        PqSignature::from_bytes(&sig),
        Err(CryptoError::SignatureLength)
    );
    sig[0] = 9;
    assert_eq!(
        PqSignature::from_bytes(&sig),
        Err(CryptoError::UnknownAlgorithm)
    );
    assert_eq!(
        PqSignature::from_hex("zz"),
        Err(CryptoError::SignatureLength)
    );
    let not_hex = "g".repeat(SIGNATURE_BYTES * 2);
    assert_eq!(
        PqSignature::from_hex(&not_hex),
        Err(CryptoError::InvalidHex)
    );
}

#[test]
fn an_invalid_ed25519_point_is_refused() {
    let mut public = key(9).public_key().as_bytes().to_vec();
    // y = 2 is not on the curve (no valid x): decompression fails.
    public[1..=ED25519_PUBLIC_BYTES].copy_from_slice(&{
        let mut y = [0u8; 32];
        y[0] = 2;
        y
    });
    assert_eq!(
        PqPublicKey::from_bytes(&public),
        Err(CryptoError::InvalidEd25519Key)
    );
}

#[test]
fn debug_output_never_contains_secret_material() {
    let key = key(10);
    let debug = format!("{key:?}");
    assert!(debug.contains(&key.address()));
    assert!(!debug.contains(&hex::encode(key.ed25519.to_bytes())));
}

#[test]
fn known_answer_seed_to_address_is_pinned() {
    // Consensus-relevant: changing the derivation labels, the encoding or the address domain
    // changes every address. Update this vector only with a deliberate format change.
    assert_eq!(key(1).address(), KAT_ADDRESS_SEED_1);
    assert_eq!(
        hex::encode(Sha256::digest(key(1).public_key().as_bytes())),
        KAT_PUBLIC_KEY_SHA256_SEED_1
    );
}

const KAT_ADDRESS_SEED_1: &str = "2d3b362e52b5c570521b4bf6b2bedf02d77f7ecf58247b01014e96ca56a454d4";
const KAT_PUBLIC_KEY_SHA256_SEED_1: &str =
    "02811135d109d9b02573e8517008b1756140a40eeb33ba60043cd39207c9f43e";

#[test]
fn components_from_two_keys_do_not_combine() {
    let (a, b) = (key(11), key(12));
    let (sig_a, sig_b) = (a.sign(b"m"), b.sign(b"m"));
    let mut mixed = sig_a.as_bytes().to_vec();
    mixed[1 + ED25519_SIGNATURE_BYTES..]
        .copy_from_slice(&sig_b.as_bytes()[1 + ED25519_SIGNATURE_BYTES..]);
    let mixed = PqSignature::from_bytes(&mixed).unwrap();
    assert!(a.public_key().verify(b"m", &mixed).is_err());
    assert!(b.public_key().verify(b"m", &mixed).is_err());
}

#[test]
fn an_mldsa_signature_under_another_context_fails() {
    let key = key(13);
    let good = key.sign(b"m");
    let other = mldsa65::sign(&key.mldsa65, &tagged_message(2, b"m"), b"other", [3u8; 32]).unwrap();
    let mut bytes = good.as_bytes().to_vec();
    bytes[1 + ED25519_SIGNATURE_BYTES..].copy_from_slice(other.as_slice());
    let forged = PqSignature::from_bytes(&bytes).unwrap();
    assert!(key.public_key().verify(b"m", &forged).is_err());
}

#[test]
fn empty_and_large_messages_sign_and_verify() {
    let key = key(14);
    for message in [Vec::new(), vec![0xab; 1 << 20]] {
        let signature = key.sign(&message);
        assert!(key.public_key().verify(&message, &signature).is_ok());
    }
}

#[test]
fn uppercase_hex_is_refused() {
    let key = key(15);
    let upper = key.public_key().to_hex().to_uppercase();
    assert_eq!(PqPublicKey::from_hex(&upper), Err(CryptoError::InvalidHex));
    let upper_sig = key.sign(b"m").to_hex().to_uppercase();
    assert_eq!(
        PqSignature::from_hex(&upper_sig),
        Err(CryptoError::InvalidHex)
    );
}

#[test]
fn small_order_and_non_canonical_ed25519_keys_are_refused() {
    let mut public = key(16).public_key().as_bytes().to_vec();
    // The identity point (y = 1) has small order.
    let mut identity = [0u8; 32];
    identity[0] = 1;
    public[1..=ED25519_PUBLIC_BYTES].copy_from_slice(&identity);
    assert_eq!(
        PqPublicKey::from_bytes(&public),
        Err(CryptoError::InvalidEd25519Key)
    );
    // y = p + 1 (2^255 - 18) is a non-canonical spelling of the identity.
    let mut non_canonical = [0xffu8; 32];
    non_canonical[0] = 0xee;
    non_canonical[31] = 0x7f;
    public[1..=ED25519_PUBLIC_BYTES].copy_from_slice(&non_canonical);
    assert_eq!(
        PqPublicKey::from_bytes(&public),
        Err(CryptoError::InvalidEd25519Key)
    );
}

/// The CI differential oracle (ADR P6): RustCrypto `ml-dsa` must derive the same ML-DSA-65 key
/// from the same seed and agree with libcrux on every accept and reject.
mod differential {
    use super::*;
    use ml_dsa::{EncodedSignature, EncodedVerifyingKey, MlDsa65, Signature, VerifyingKey};

    fn ml_seed(seed: &[u8; SEED_BYTES]) -> [u8; SEED_BYTES] {
        let mut out = [0u8; SEED_BYTES];
        Hkdf::<Sha256>::new(None, seed)
            .expand(MLDSA65_SEED_LABEL, &mut out)
            .unwrap();
        out
    }

    fn rustcrypto_accepts(public: &PqPublicKey, message: &[u8], signature: &[u8]) -> bool {
        let vk_bytes = &public.as_bytes()[1 + ED25519_PUBLIC_BYTES..];
        let vk = VerifyingKey::<MlDsa65>::decode(
            &EncodedVerifyingKey::<MlDsa65>::try_from(vk_bytes).unwrap(),
        );
        let Ok(encoded) = EncodedSignature::<MlDsa65>::try_from(signature) else {
            return false;
        };
        let Some(sig) = Signature::<MlDsa65>::decode(&encoded) else {
            return false;
        };
        vk.verify_with_context(
            &tagged_message(public.as_bytes()[0], message),
            MLDSA_CONTEXT,
            &sig,
        )
    }

    fn libcrux_accepts(public: &PqPublicKey, message: &[u8], signature: &[u8]) -> bool {
        let Ok(sig) = <[u8; MLDSA65_SIGNATURE_BYTES]>::try_from(signature) else {
            return false;
        };
        mldsa65::verify(
            &public.mldsa65(),
            &tagged_message(public.as_bytes()[0], message),
            MLDSA_CONTEXT,
            &MLDSA65Signature::new(sig),
        )
        .is_ok()
    }

    /// ML-DSA-65 hint encoding: omega (55) + k (6) bytes at the end of a signature.
    const HINT_BYTES: usize = 61;

    #[test]
    fn verification_agrees_when_the_public_key_is_mutated() {
        let key = key(40);
        let signature = key.sign(b"m");
        let ml_sig = &signature.as_bytes()[1 + ED25519_SIGNATURE_BYTES..];
        for index in [
            1 + ED25519_PUBLIC_BYTES,
            1 + ED25519_PUBLIC_BYTES + 40,
            PUBLIC_KEY_BYTES - 1,
        ] {
            let mut bytes = key.public_key().as_bytes().to_vec();
            bytes[index] ^= 0x10;
            let mutated = PqPublicKey::from_bytes(&bytes).unwrap();
            assert!(!libcrux_accepts(&mutated, b"m", ml_sig));
            assert!(!rustcrypto_accepts(&mutated, b"m", ml_sig));
        }
    }

    #[test]
    fn keygen_matches_rustcrypto() {
        for seed_byte in 0..8u8 {
            let seed = [seed_byte; SEED_BYTES];
            let ours = PqSigningKey::from_seed(&seed);
            let theirs = ml_dsa::SigningKey::<MlDsa65>::from_seed(&ml_seed(&seed).into());
            assert_eq!(
                &ours.public_key().as_bytes()[1 + ED25519_PUBLIC_BYTES..],
                theirs.verifying_key().encode().as_slice()
            );
        }
    }

    #[test]
    fn verification_agrees_on_valid_and_mutated_signatures() {
        let mut rng_state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            rng_state ^= rng_state << 13;
            rng_state ^= rng_state >> 7;
            rng_state ^= rng_state << 17;
            rng_state
        };
        for round in 0..64u8 {
            let key = key(round);
            let message = next().to_be_bytes();
            let signature = key.sign(&message);
            let ml_sig = &signature.as_bytes()[1 + ED25519_SIGNATURE_BYTES..];
            assert!(libcrux_accepts(key.public_key(), &message, ml_sig));
            assert!(rustcrypto_accepts(key.public_key(), &message, ml_sig));
            for attempt in 0..12 {
                let mut mutated = ml_sig.to_vec();
                // Every third mutation lands in the hint region (the last 61 bytes).
                let span = if attempt % 3 == 0 {
                    HINT_BYTES
                } else {
                    MLDSA65_SIGNATURE_BYTES
                };
                let offset = MLDSA65_SIGNATURE_BYTES - span;
                let index = offset + usize::try_from(next() % span as u64).unwrap();
                mutated[index] ^= 1 << (next() % 8);
                assert_eq!(
                    libcrux_accepts(key.public_key(), &message, &mutated),
                    rustcrypto_accepts(key.public_key(), &message, &mutated),
                    "implementations disagree (round {round}, byte {index})"
                );
            }
        }
    }
}

#[test]
#[ignore = "prints the known-answer vector; run once after a deliberate format change"]
fn print_known_answer_vector() {
    println!("address {}", key(1).address());
    println!(
        "pk_sha256 {}",
        hex::encode(Sha256::digest(key(1).public_key().as_bytes()))
    );
}
