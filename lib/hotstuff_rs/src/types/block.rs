/*
    Copyright © 2023, ParallelChain Lab
    Licensed under the Apache License, Version 2.0: http://www.apache.org/licenses/LICENSE-2.0
*/

//! `Block` type and its methods.

use borsh::{BorshDeserialize, BorshSerialize};

use crate::{
    block_tree::{
        accessors::internal::{BlockTreeError, BlockTreeSingleton},
        pluggables::KVStore,
    },
    hotstuff::types::PhaseCertificate,
    types::{
        crypto_primitives::{CryptoHasher, Digest},
        data_types::*,
    },
};

use super::signed_messages::Certificate;

/// Cryptographically hashed, `justify`-linked payload that mutates the
/// [app state and validator set](crate::app#two-app-mutable-states-app-state-and-validator-set) when
/// committed.
///
/// # Permissible variants of `justify.phase`s
///
/// `block.justify.phase` must be `Generic` or `Decide`. This invariant is enforced in two places:
/// 1. When a validator creates a `Block` using [`new`](Self::new).
/// 2. When a replica receives a `Proposal` containing `block` and checks the
///    [`safe_block`](crate::block_tree::invariants::safe_block) predicate.
#[derive(Clone, BorshSerialize, BorshDeserialize)]
pub struct Block {
    pub height: BlockHeight,

    /// Library-computed cryptographic hash over `(height, justify body, justify signatures root,
    /// data_hash)` (MIRASET PATCH #26).
    pub hash: CryptoHash,

    /// `PhaseCertificate` linking this block with its parent block.
    pub justify: PhaseCertificate,

    /// `App`-provided cryptographic hash over `data`.
    pub data_hash: CryptoHash,
    pub data: Data,
}

impl Block {
    /// Create a new block with the specified `height`, `justify`, `data_hash`, and `data`, computing
    /// [`hash`](Self::hash) automatically.
    ///
    /// # Panics
    ///
    /// `justify.phase` must be `Generic` or `Decide`. This function panics otherwise.
    pub fn new(
        height: BlockHeight,
        justify: PhaseCertificate,
        data_hash: CryptoHash,
        data: Data,
    ) -> Block {
        assert!(justify.phase.is_generic() || justify.phase.is_decide());

        Block {
            height,
            hash: Block::hash(height, &justify, &data_hash),
            justify,
            data_hash,
            data,
        }
    }

    pub fn hash(
        height: BlockHeight,
        justify: &PhaseCertificate,
        data_hash: &CryptoHash,
    ) -> CryptoHash {
        // MIRASET PATCH #26 (vault ADR-0020): the certificate's signatures enter only through
        // their root, so a committed block can drop them and keep its hash. Upstream hashed the
        // whole certificate.
        let mut hasher = CryptoHasher::new();
        hasher.update(&height.try_to_vec().unwrap());
        hasher.update(
            &(justify.chain_id, justify.view, justify.block, justify.phase)
                .try_to_vec()
                .unwrap(),
        );
        hasher.update(justify.signatures.root().bytes());
        hasher.update(&data_hash.try_to_vec().unwrap());
        CryptoHash::new(hasher.finalize().into())
    }

    /// Checks if hash and justify are cryptographically correct.
    pub fn is_correct<K: KVStore>(
        &self,
        block_tree: &BlockTreeSingleton<K>,
    ) -> Result<bool, BlockTreeError> {
        Ok(
            self.hash == Block::hash(self.height, &self.justify, &self.data_hash)
                && self.justify.is_correct(block_tree)?,
        )
    }
}

/// MIRASET PATCH #26 (vault ADR-0020): a validator keeps the certificate signatures of every
/// block at a height `h` with `h % CERTIFICATE_CHECKPOINT_INTERVAL == 1`, that is the certificate
/// of every 256th block, so a header chain proving older blocks is at most this long.
pub const CERTIFICATE_CHECKPOINT_INTERVAL: u64 = 256;

/// MIRASET PATCH #26: whether a block at `height` keeps its parent certificate's signatures.
/// Blocks justified by the genesis PC are never pruned either
/// ([`prune_certificate_signatures`](crate::block_tree::pruning::prune_certificate_signatures)).
pub const fn keeps_certificate(height: BlockHeight) -> bool {
    height.int() % CERTIFICATE_CHECKPOINT_INTERVAL == 1
}

impl Block {
    /// MIRASET PATCH #26: whether `hash` is the hash of this block's other fields.
    pub fn has_correct_hash(&self) -> bool {
        self.hash == Block::hash(self.height, &self.justify, &self.data_hash)
    }
}

/// MIRASET PATCH #26: a block without its data, as block sync proofs carry it.
#[derive(Clone, BorshSerialize, BorshDeserialize)]
pub struct BlockHeader {
    /// The block's height.
    pub height: BlockHeight,
    /// The block's hash as claimed: check it with [`has_correct_hash`](Self::has_correct_hash).
    pub hash: CryptoHash,
    /// The block's parent certificate, pruned or not.
    pub justify: PhaseCertificate,
    /// The app's hash over the block's data, which the header leaves out.
    pub data_hash: CryptoHash,
}

impl BlockHeader {
    /// The header of `block`.
    pub fn of(block: &Block) -> Self {
        Self {
            height: block.height,
            hash: block.hash,
            justify: block.justify.clone(),
            data_hash: block.data_hash,
        }
    }

    /// Whether `hash` is the hash of the header's other fields.
    pub fn has_correct_hash(&self) -> bool {
        self.hash == Block::hash(self.height, &self.justify, &self.data_hash)
    }
}

#[cfg(test)]
#[path = "certificate_pruning_tests.rs"]
mod certificate_pruning_tests;
