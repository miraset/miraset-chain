//! MIRASET PATCH #26 (vault ADR-0020): a certificate whose signatures were pruned still drives
//! commits, but never becomes the highest or the locked PC (peers could not verify it).

use super::*;
use crate::hotstuff::types::{Phase, PhaseCertificate};
use crate::test_mem_db::MemDB;
use crate::types::{
    data_types::{BlockHeight, ChainID, Data, Power, SignatureSet, ViewNumber},
    hybrid_signature::PqSigningKey,
    update_sets::AppStateUpdates,
    validator_set::{ValidatorSet, ValidatorSetState},
};

const CHAIN: ChainID = ChainID::new(7);

fn certificate(block: CryptoHash, view: u64, pruned: bool) -> PhaseCertificate {
    let signatures = SignatureSet::new(1);
    PhaseCertificate {
        chain_id: CHAIN,
        view: ViewNumber::new(view),
        block,
        phase: Phase::Generic,
        signatures: if pruned {
            signatures.pruned()
        } else {
            signatures
        },
    }
}

/// Blocks at heights 0..=2, each justified by a Generic PC for its parent in consecutive views
/// 1 and 2 (`pruned` or not), and the PC for block 2 in view 3.
fn chain(pruned: bool) -> (BlockTreeSingleton<MemDB>, Vec<Block>, PhaseCertificate) {
    let key = PqSigningKey::from_seed(&[1u8; 32]);
    let mut validator_set = ValidatorSet::new();
    validator_set.put(key.public_key(), Power::new(1));
    let state = ValidatorSetState::new(validator_set.clone(), validator_set, None, true);
    let mut block_tree = BlockTreeSingleton::new(MemDB::new());
    block_tree
        .initialize(&AppStateUpdates::new(), &state)
        .unwrap();

    let mut blocks: Vec<Block> = Vec::new();
    let mut justify = PhaseCertificate::genesis_pc();
    for height in 0..3u64 {
        let block = Block::new(
            BlockHeight::new(height),
            justify,
            CryptoHash::new([height as u8; 32]),
            Data::new(vec![]),
        );
        block_tree.insert(&block, None, None).unwrap();
        justify = certificate(block.hash, height + 1, pruned);
        blocks.push(block);
    }
    (block_tree, blocks, justify)
}

#[test]
fn a_pruned_certificate_commits_but_is_neither_highest_nor_locked() {
    let (mut block_tree, blocks, justify) = chain(true);
    block_tree.update(&justify, &None).unwrap();

    assert!(block_tree.highest_pc().unwrap().is_genesis_pc());
    assert!(block_tree.locked_pc().unwrap().is_genesis_pc());
    assert_eq!(
        block_tree.highest_committed_block().unwrap(),
        Some(blocks[0].hash)
    );
}

#[test]
fn a_full_certificate_still_becomes_highest_and_locked() {
    let (mut block_tree, blocks, justify) = chain(false);
    block_tree.update(&justify, &None).unwrap();

    assert_eq!(block_tree.highest_pc().unwrap().view, ViewNumber::new(3));
    assert_eq!(block_tree.locked_pc().unwrap().block, blocks[1].hash);
    assert_eq!(
        block_tree.highest_committed_block().unwrap(),
        Some(blocks[0].hash)
    );
}
