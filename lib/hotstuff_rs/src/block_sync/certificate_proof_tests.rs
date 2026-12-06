//! MIRASET PATCH #26 tests: which pruned blocks a sync response proves.

use super::*;
use crate::block_tree::pluggables::{KVGet, KVStore, WriteBatch};
use crate::{
    hotstuff::types::Phase,
    test_mem_db::MemDB,
    types::{
        crypto_primitives::validator_signing_message,
        data_types::{ChainID, Data, Power, SignatureBytes, SignatureSet, ViewNumber},
        hybrid_signature::PqSigningKey,
        update_sets::AppStateUpdates,
        validator_set::{ValidatorSet, ValidatorSetState},
    },
};
use borsh::BorshSerialize;

const CHAIN: ChainID = ChainID::new(7);

fn validator() -> PqSigningKey {
    PqSigningKey::from_seed(&[1u8; 32])
}

fn block_tree() -> BlockTreeSingleton<MemDB> {
    let mut validator_set = ValidatorSet::new();
    validator_set.put(validator().public_key(), Power::new(1));
    let state = ValidatorSetState::new(validator_set.clone(), validator_set, None, true);
    let mut block_tree = BlockTreeSingleton::new(MemDB::new());
    block_tree
        .initialize(&AppStateUpdates::new(), &state)
        .unwrap();
    block_tree
}

/// A Generic PC for `block` in `view`, signed by `signer`.
fn certificate(block: CryptoHash, view: u64, signer: &PqSigningKey) -> PhaseCertificate {
    let view = ViewNumber::new(view);
    let message = (CHAIN, view, block, Phase::Generic).try_to_vec().unwrap();
    let mut signatures = SignatureSet::new(1);
    signatures.set(
        0,
        Some(SignatureBytes::new(
            signer.sign(&validator_signing_message(&message)),
        )),
    );
    PhaseCertificate {
        chain_id: CHAIN,
        view,
        block,
        phase: Phase::Generic,
        signatures,
    }
}

fn child(parent: &Block, signer: &PqSigningKey, data: u8) -> Block {
    let height = parent.height + 1;
    Block::new(
        height,
        certificate(parent.hash, height.int(), signer),
        CryptoHash::new([data; 32]),
        Data::new(vec![]),
    )
}

/// Blocks at heights 0..=5, each certified by the validator.
fn chain() -> Vec<Block> {
    let genesis = Block::new(
        BlockHeight::new(0),
        PhaseCertificate::genesis_pc(),
        CryptoHash::new([0u8; 32]),
        Data::new(vec![]),
    );
    let mut blocks = vec![genesis];
    for height in 1..=5u8 {
        let next = child(blocks.last().unwrap(), &validator(), height);
        blocks.push(next);
    }
    blocks
}

/// `block` with its parent certificate's signatures replaced by their root.
fn pruned(block: &Block) -> Block {
    let mut block = block.clone();
    block.justify.signatures = block.justify.signatures.pruned();
    assert!(block.has_correct_hash(), "pruning keeps the hash");
    block
}

fn hashes(blocks: &[Block]) -> Vec<CryptoHash> {
    blocks.iter().map(|block| block.hash).collect()
}

/// Response: blocks 1..=3 pruned. Proof: header 4 pruned, header 5 full.
fn pruned_response(chain: &[Block]) -> (Vec<Block>, Vec<BlockHeader>) {
    let blocks = chain[1..=3].iter().map(pruned).collect();
    let proof = vec![
        BlockHeader::of(&pruned(&chain[4])),
        BlockHeader::of(&chain[5]),
    ];
    (blocks, proof)
}

#[test]
fn a_proof_to_a_kept_certificate_certifies_every_pruned_block() {
    let chain = chain();
    let (blocks, proof) = pruned_response(&chain);
    let certified = certified_blocks(&blocks, &proof, &block_tree()).unwrap();
    for hash in hashes(&chain[..=4]) {
        assert!(certified.contains(&hash));
    }
}

#[test]
fn pruned_blocks_without_a_proof_are_not_certified() {
    let chain = chain();
    let (blocks, _) = pruned_response(&chain);
    let certified = certified_blocks(&blocks, &[], &block_tree()).unwrap();
    for hash in hashes(&blocks) {
        assert!(!certified.contains(&hash));
    }
}

#[test]
fn a_header_with_a_wrong_hash_breaks_the_chain_below_it() {
    let chain = chain();
    let (blocks, mut proof) = pruned_response(&chain);
    proof[0].data_hash = CryptoHash::new([9u8; 32]);
    let certified = certified_blocks(&blocks, &proof, &block_tree()).unwrap();
    for hash in hashes(&blocks) {
        assert!(!certified.contains(&hash));
    }
}

#[test]
fn a_top_certificate_not_signed_by_the_validator_set_certifies_nothing() {
    let chain = chain();
    let (blocks, mut proof) = pruned_response(&chain);
    let outsider = PqSigningKey::from_seed(&[2u8; 32]);
    proof[1] = BlockHeader::of(&child(&chain[4], &outsider, 5));
    let certified = certified_blocks(&blocks, &proof, &block_tree()).unwrap();
    assert!(certified.is_empty());
}

#[test]
fn a_substituted_block_is_not_certified_and_the_chain_stops_there() {
    let chain = chain();
    let (mut blocks, proof) = pruned_response(&chain);
    // Same parent, other data: block 2 replaced, so block 3 no longer names it.
    let forged = pruned(&child(&chain[1], &validator(), 42));
    blocks[1] = forged.clone();
    let certified = certified_blocks(&blocks, &proof, &block_tree()).unwrap();
    assert!(certified.contains(&blocks[2].hash));
    assert!(!certified.contains(&forged.hash));
    assert!(!certified.contains(&blocks[0].hash));
}

#[test]
fn a_full_block_in_the_response_certifies_the_pruned_blocks_below_it() {
    let chain = chain();
    let blocks = vec![pruned(&chain[1]), pruned(&chain[2]), chain[3].clone()];
    let certified = certified_blocks(&blocks, &[], &block_tree()).unwrap();
    assert!(certified.contains(&chain[1].hash) && certified.contains(&chain[2].hash));
    assert!(!certified.contains(&chain[3].hash));
}

#[test]
fn an_overlong_proof_certifies_nothing() {
    let chain = chain();
    let (blocks, proof) = pruned_response(&chain);
    let padding = (proof.len() as u64..=CERTIFICATE_CHECKPOINT_INTERVAL)
        .map(|_| BlockHeader::of(&pruned(&chain[4])));
    let mut long = vec![proof[0].clone()];
    long.extend(padding);
    long.push(proof[1].clone());
    assert!(long.len() as u64 > CERTIFICATE_CHECKPOINT_INTERVAL);
    assert!(certified_blocks(&blocks, &long, &block_tree())
        .unwrap()
        .is_empty());
}

#[test]
fn a_response_without_pruned_blocks_needs_no_work() {
    let chain = chain();
    let certified = certified_blocks(&chain[1..=3], &[], &block_tree()).unwrap();
    assert!(certified.is_empty());
}

/// A store holding [`chain`] (heights 0..=5) and two more blocks, with a certificate for the
/// last of them, so heights 0..=5 end up committed (the PC for height 7 commits height 5).
fn committed_store() -> (MemDB, Vec<Block>) {
    let store = MemDB::new();
    let mut validator_set = ValidatorSet::new();
    validator_set.put(validator().public_key(), Power::new(1));
    let state = ValidatorSetState::new(validator_set.clone(), validator_set, None, true);
    let mut tree = BlockTreeSingleton::new(store.clone());
    tree.initialize(&AppStateUpdates::new(), &state).unwrap();
    let mut blocks = chain();
    for data in 6..=7u8 {
        let next = child(blocks.last().unwrap(), &validator(), data);
        blocks.push(next);
    }
    let tip = child(blocks.last().unwrap(), &validator(), 8);
    for block in &blocks {
        tree.insert(block, None, None).unwrap();
        tree.update(&block.justify, &None).unwrap();
    }
    tree.update(&tip.justify, &None).unwrap();
    assert!(store
        .block_at_height(BlockHeight::new(5))
        .unwrap()
        .is_some());
    assert!(store
        .block_at_height(BlockHeight::new(6))
        .unwrap()
        .is_none());
    (store, blocks)
}

fn prune(store: &mut MemDB, block: &Block) -> bool {
    use crate::block_tree::pruning::prune_certificate_signatures;
    let mut batch = <MemDB as KVStore>::WriteBatch::new();
    let pruned = prune_certificate_signatures(&*store, &mut batch, &block.hash).unwrap();
    store.write(batch);
    pruned
}

#[test]
fn only_committed_non_checkpoint_blocks_are_pruned_and_only_once() {
    let (mut store, blocks) = committed_store();
    assert!(
        !prune(&mut store, &blocks[0]),
        "justified by the genesis PC"
    );
    assert!(
        !prune(&mut store, &blocks[1]),
        "checkpoint: height 1 mod 256"
    );
    for block in &blocks[2..=4] {
        assert!(prune(&mut store, block));
        assert!(!prune(&mut store, block), "already pruned");
    }
    assert!(!prune(&mut store, &blocks[6]), "not committed");
}

#[test]
fn the_server_proves_pruned_blocks_and_the_client_accepts_them() {
    use crate::block_tree::accessors::public::BlockTreeCamera;
    let (mut store, blocks) = committed_store();
    for block in &blocks[2..=4] {
        prune(&mut store, block);
    }
    let camera = BlockTreeCamera::new(store.clone());
    let (response, proof) = {
        let snapshot = camera.snapshot();
        let response = snapshot
            .blocks_from_height_to_newest(BlockHeight::new(1), 3, u64::MAX)
            .unwrap();
        let proof = snapshot
            .certificate_proof(response.last().unwrap())
            .unwrap();
        (response, proof)
    };
    assert_eq!(hashes(&response), hashes(&blocks[1..=3]));
    assert!(response[1].justify.signatures.is_pruned());
    // Header 4 (pruned), then header 5, whose certificate kept its signatures.
    assert_eq!(proof.len(), 2);
    assert!(proof[0].justify.signatures.is_pruned());
    assert!(!proof[1].justify.signatures.is_pruned());

    let certified = certified_blocks(&response, &proof, &block_tree()).unwrap();
    for block in &response {
        assert!(block.has_correct_hash());
        assert!(
            certified.contains(&block.hash),
            "height {}",
            block.height.int()
        );
    }

    let full_last = camera.snapshot().certificate_proof(&blocks[5]).unwrap();
    assert!(
        full_last.is_empty(),
        "no proof when the last block is not pruned"
    );
}

/// Review finding (CRITICAL, fixed): a forged pruned block claiming the hash of a certified
/// block, placed under that block's real child, must not borrow its certificate.
#[test]
fn a_block_claiming_a_certified_hash_is_not_accepted() {
    let chain = chain();
    let mut forged = pruned(&chain[2]);
    forged.data_hash = CryptoHash::new([0xee; 32]);
    forged.justify.view = ViewNumber::new(99);
    assert_eq!(forged.hash, chain[2].hash, "claims the real block's hash");
    assert!(!forged.has_correct_hash());
    // Response: the forged block, then the real full block 3 whose certificate names hash 2.
    let blocks = vec![forged.clone(), chain[3].clone()];
    let certified = certified_blocks(&blocks, &[], &block_tree()).unwrap();
    assert!(!certified.contains(&chain[2].hash));
    assert!(!pruned_block_is_certified(&forged, &certified));

    // Even if the set holds the hash (certified elsewhere), the block check recomputes it.
    let honest =
        certified_blocks(&[pruned(&chain[2]), chain[3].clone()], &[], &block_tree()).unwrap();
    assert!(honest.contains(&chain[2].hash));
    assert!(pruned_block_is_certified(&pruned(&chain[2]), &honest));
    assert!(!pruned_block_is_certified(&forged, &honest));
}

#[test]
fn a_response_forces_at_most_a_few_certificate_verifications() {
    // Alternate pruned and full links: each full link above a pruned one is a verification.
    let mut blocks = chain();
    while blocks.len() < 2 * (MAX_PROOF_VERIFICATIONS + 2) {
        let next = child(blocks.last().unwrap(), &validator(), blocks.len() as u8);
        blocks.push(next);
    }
    let response: Vec<Block> = blocks[1..]
        .iter()
        .enumerate()
        .map(|(i, block)| {
            if i % 2 == 0 {
                pruned(block)
            } else {
                block.clone()
            }
        })
        .collect();
    let certified = certified_blocks(&response, &[], &block_tree()).unwrap();
    let proven = response
        .iter()
        .filter(|block| block.justify.signatures.is_pruned())
        .filter(|block| pruned_block_is_certified(block, &certified))
        .count();
    // Only the top runs are proven; walking stops after the budget.
    assert!(proven <= verification_budget(response.len()));
    assert!(proven > 0);
}

#[test]
fn the_budget_covers_every_checkpoint_an_honest_response_crosses() {
    let interval = CERTIFICATE_CHECKPOINT_INTERVAL as usize;
    for blocks in [1, 50, interval, 4 * interval, 10 * interval + 1] {
        let checkpoints_crossed = blocks / interval + 1;
        // One per crossed checkpoint, plus the top of the proof.
        assert!(
            verification_budget(blocks) >= checkpoints_crossed + 1,
            "{blocks} blocks"
        );
    }
}
