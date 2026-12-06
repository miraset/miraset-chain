//! MIRASET PATCH #26 tests (vault ADR-0020): a certificate's signatures can be replaced by
//! their root without changing the block hash, and a pruned set never counts as signed.

use super::*;
use crate::hotstuff::types::{Phase, PhaseCertificate};
use crate::types::hybrid_signature::{PqSignature, PqSigningKey, SIGNATURE_BYTES};

fn certificate(signers: &[u8]) -> PhaseCertificate {
    let mut signatures = SignatureSet::new(signers.len() + 1);
    for (position, seed) in signers.iter().enumerate() {
        let key = PqSigningKey::from_seed(&[*seed; 32]);
        signatures.set(position, Some(SignatureBytes::new(key.sign(b"vote"))));
    }
    PhaseCertificate {
        chain_id: ChainID::new(7),
        view: ViewNumber::new(11),
        block: CryptoHash::new([3u8; 32]),
        phase: Phase::Generic,
        signatures,
    }
}

fn block_with(justify: PhaseCertificate) -> Block {
    Block::new(
        BlockHeight::new(12),
        justify,
        CryptoHash::new([5u8; 32]),
        Data::new(vec![]),
    )
}

#[test]
fn pruning_keeps_the_block_hash_and_the_root() {
    let full = certificate(&[1, 2]);
    let mut pruned = full.clone();
    pruned.signatures = full.signatures.pruned();

    assert!(pruned.signatures.is_pruned() && !full.signatures.is_pruned());
    assert_eq!(pruned.signatures.root(), full.signatures.root());
    assert!(
        pruned.signatures.pruned() == pruned.signatures,
        "pruning is idempotent"
    );
    let block = block_with(full);
    assert_eq!(
        Block::hash(block.height, &pruned, &block.data_hash),
        block.hash
    );
}

#[test]
fn the_hash_commits_to_every_signature_and_to_the_body() {
    let base = block_with(certificate(&[1, 2]));
    let other_signatures = block_with(certificate(&[1, 4]));
    assert_ne!(base.hash, other_signatures.hash);

    let mut other_view = certificate(&[1, 2]);
    other_view.view = ViewNumber::new(12);
    other_view.signatures = base.justify.signatures.pruned();
    assert_ne!(
        Block::hash(base.height, &other_view, &base.data_hash),
        base.hash,
        "a pruned root does not detach the certificate body"
    );
}

#[test]
fn a_pruned_set_holds_no_signatures() {
    let pruned = certificate(&[1, 2]).signatures.pruned();
    assert_eq!(pruned.len(), 0);
    assert_eq!(pruned.iter().count(), 0);
    assert!(pruned != SignatureSet::genesis());
    assert_ne!(pruned.root(), SignatureSet::genesis().root());
}

#[test]
fn a_pruned_set_round_trips_through_borsh() {
    use borsh::{BorshDeserialize, BorshSerialize};
    let pruned = certificate(&[1]).signatures.pruned();
    let bytes = pruned.try_to_vec().unwrap();
    assert_eq!(bytes.len(), 1 + 32, "variant tag and root");
    assert!(SignatureSet::try_from_slice(&bytes).unwrap() == pruned);
}

/// A fixed signature: the hybrid tag, then a byte pattern (decoding checks only the encoding).
fn fixed_signature() -> SignatureBytes {
    let mut bytes = vec![0x5a; SIGNATURE_BYTES];
    bytes[0] = 2;
    SignatureBytes::new(PqSignature::from_bytes(&bytes).expect("canonical length and tag"))
}

/// Known answers: pin the root and the block hash so an accidental change of either encoding
/// fails here. Values cross-checked with an independent Python computation (hashlib, struct).
#[test]
fn the_root_and_the_block_hash_match_known_answers() {
    let mut signatures = SignatureSet::new(2);
    signatures.set(1, Some(fixed_signature()));
    let justify = PhaseCertificate {
        chain_id: ChainID::new(7),
        view: ViewNumber::new(11),
        block: CryptoHash::new([3u8; 32]),
        phase: Phase::Generic,
        signatures,
    };
    let hash = Block::hash(BlockHeight::new(12), &justify, &CryptoHash::new([5u8; 32]));
    assert_eq!(
        hex::encode(justify.signatures.root().bytes()),
        "f1ede25b9c65652e1b68e9a49f4122b56428f98c9922a8f1ce6f7089f6a6f0f2"
    );
    assert_eq!(
        hex::encode(hash.bytes()),
        "f70219177c1ac9cc748fbee44ac36987acb4c15437e5a5a5ee6dce7a005bbaad"
    );
}

#[test]
fn a_full_set_round_trips_and_unknown_tags_are_refused() {
    use borsh::{BorshDeserialize, BorshSerialize};
    let mut full = SignatureSet::new(2);
    full.set(0, Some(fixed_signature()));
    let bytes = full.try_to_vec().unwrap();
    assert_eq!(bytes[0], 0, "signatures variant");
    assert!(SignatureSet::try_from_slice(&bytes).unwrap() == full);

    let mut unknown = certificate(&[1]).signatures.pruned().try_to_vec().unwrap();
    unknown[0] = 2;
    assert!(SignatureSet::try_from_slice(&unknown).is_err());
}

#[test]
fn get_is_none_out_of_range_and_once_pruned() {
    let full = certificate(&[1]).signatures;
    assert!(full.get(0).is_some_and(Option::is_some));
    assert!(full.get(1).is_some_and(Option::is_none));
    assert!(full.get(2).is_none());
    assert!(full.pruned().get(0).is_none());
}
