//! MIRASET PATCH #27: known-answer vectors for the hybrid construction itself (miraset-chain
//! `docs/adr/proposal-post-quantum-signatures.md` §4 risks, §14). The ACVP and Wycheproof files
//! cover ML-DSA-65 alone; these fix what this module adds on top: the HKDF seed split, the
//! tagged encodings, the address, the `0x02 ‖ message` binding and the ML-DSA context. They are
//! the reference for any other implementation (wallets, SDKs) of the scheme.
//!
//! `test_vectors/hybrid_ed25519_mldsa65.txt` is generated once by the ignored test below
//! (signing is hedged, so regenerating gives other signatures; keys and addresses stay).

use super::*;

const VECTORS: &str = include_str!("../../test_vectors/hybrid_ed25519_mldsa65.txt");

/// Seeds and messages of the vectors: edge seeds, a counting seed, and messages from empty to
/// longer than one SHA-256 block, including a validator-domain message.
fn cases() -> Vec<([u8; SEED_BYTES], Vec<u8>)> {
    let counting: [u8; SEED_BYTES] = std::array::from_fn(|i| i as u8);
    let mut validator = b"MIRASET:VALIDATOR:v1".to_vec();
    validator.extend_from_slice(&[7u8; 40]);
    vec![
        ([0u8; SEED_BYTES], Vec::new()),
        ([1u8; SEED_BYTES], b"abc".to_vec()),
        ([0xffu8; SEED_BYTES], (0..=255u8).collect()),
        (counting, validator),
        ([0x5au8; SEED_BYTES], vec![0u8; 1000]),
    ]
}

fn field(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        "-".into()
    } else {
        hex::encode(bytes)
    }
}

fn unfield(text: &str) -> Vec<u8> {
    if text == "-" {
        Vec::new()
    } else {
        hex::decode(text).expect("lowercase hex")
    }
}

/// Print the vector file: `cargo test --lib generate_hybrid_vectors -- --ignored --nocapture`.
#[test]
#[ignore = "generates test_vectors/hybrid_ed25519_mldsa65.txt"]
fn generate_hybrid_vectors() {
    println!("# Hybrid Ed25519 + ML-DSA-65 (tag 2) known-answer vectors, MIRASET PATCH #27.");
    println!("# seed message public_key address signature  (hex; '-' is empty)");
    for (seed, message) in cases() {
        let key = PqSigningKey::from_seed(&seed);
        let signature = key.sign(&message);
        println!(
            "{} {} {} {} {}",
            hex::encode(seed),
            field(&message),
            key.public_key().to_hex(),
            key.address(),
            signature.to_hex()
        );
    }
}

#[test]
fn hybrid_known_answer_vectors() {
    let mut count = 0;
    for line in VECTORS
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
    {
        let record: Vec<&str> = line.split(' ').collect();
        let seed: [u8; SEED_BYTES] = unfield(record[0]).try_into().expect("32-byte seed");
        let message = unfield(record[1]);
        let public = PqPublicKey::from_hex(record[2]).expect("valid key");
        let signature = PqSignature::from_hex(record[4]).expect("valid signature");

        // Seed split and encodings.
        let signer = PqSigningKey::from_seed(&seed);
        assert_eq!(signer.public_key(), &public);
        assert_eq!(public.address(), record[3]);
        assert_eq!(public.verify(&message, &signature), Ok(()));

        // The construction, component by component: both halves sign `0x02 ‖ message`, the
        // ML-DSA half under the context `MIRASET:PQ:v1`.
        let tagged = tagged_message(SigAlg::Ed25519MlDsa65 as u8, &message);
        let ed_key = ed25519_dalek::VerifyingKey::from_bytes(&public.ed25519_bytes()).unwrap();
        let ed_sig = ed25519_dalek::Signature::from_slice(
            &signature.as_bytes()[1..=ED25519_SIGNATURE_BYTES],
        )
        .unwrap();
        assert!(ed_key.verify_strict(&tagged, &ed_sig).is_ok());
        let ml_sig: [u8; MLDSA65_SIGNATURE_BYTES] = signature.as_bytes()
            [1 + ED25519_SIGNATURE_BYTES..]
            .try_into()
            .unwrap();
        assert!(mldsa65::verify(
            &public.mldsa65(),
            &tagged,
            MLDSA_CONTEXT,
            &MLDSA65Signature::new(ml_sig)
        )
        .is_ok());

        // Either half alone is not enough, and the untagged message does not verify.
        for at in [1, SIGNATURE_BYTES - 1] {
            let mut forged = signature.as_bytes().to_vec();
            forged[at] ^= 1;
            let forged = PqSignature::from_bytes(&forged).unwrap();
            assert!(public.verify(&message, &forged).is_err());
        }
        assert!(ed_key.verify_strict(&message, &ed_sig).is_err());
        count += 1;
    }
    assert_eq!(count, cases().len());
}
