//! General purpose, read-only interface for querying the Block Tree.

use crate::{
    hotstuff::types::PhaseCertificate,
    pacemaker::types::TimeoutCertificate,
    types::{
        block::{Block, BlockHeader, CERTIFICATE_CHECKPOINT_INTERVAL},
        data_types::{BlockHeight, ChildrenList, CryptoHash, Data, DataLen, Datum, ViewNumber},
        update_sets::AppStateUpdates,
        validator_set::{ValidatorSet, ValidatorSetState, ValidatorSetUpdatesStatus},
    },
};

use super::super::pluggables::{KVGet, KVStore};

use super::internal::BlockTreeError;

/// A factory for [`BlockTreeSnapshot`]s.
#[derive(Clone)]
pub struct BlockTreeCamera<K: KVStore>(K);

impl<K: KVStore> BlockTreeCamera<K> {
    pub fn new(kv_store: K) -> Self {
        BlockTreeCamera(kv_store)
    }

    pub fn snapshot(&self) -> BlockTreeSnapshot<K::Snapshot<'_>> {
        BlockTreeSnapshot(self.0.snapshot())
    }
}

/// A read-only view into the block tree that is guaranteed to stay unchanged.
pub struct BlockTreeSnapshot<S: KVGet>(pub(super) S);

impl<S: KVGet> BlockTreeSnapshot<S> {
    pub(crate) fn new(kv_snapshot: S) -> Self {
        BlockTreeSnapshot(kv_snapshot)
    }

    /* ↓↓↓ Used for syncing ↓↓↓ */

    /// MIRASET PATCH #26 (vault ADR-0020): the proof for a sync response whose last block is
    /// `last`. Empty unless `last`'s parent certificate was pruned; otherwise the headers of the
    /// committed blocks after it, up to and including the first whose parent certificate kept its
    /// signatures. Empty as well when no such block is found within
    /// [`CERTIFICATE_CHECKPOINT_INTERVAL`] headers (the client then refuses the pruned blocks).
    pub(crate) fn certificate_proof(
        &self,
        last: &Block,
    ) -> Result<Vec<BlockHeader>, BlockTreeError> {
        if !last.justify.signatures.is_pruned() {
            return Ok(Vec::new());
        }
        let mut proof = Vec::new();
        let mut height = last.height;
        while (proof.len() as u64) < CERTIFICATE_CHECKPOINT_INTERVAL {
            height += 1;
            let Some(hash) = self.0.block_at_height(height)? else {
                break;
            };
            let block = self
                .0
                .block(&hash)?
                .ok_or(BlockTreeError::BlockExpectedButNotFound { block: hash })?;
            let header = BlockHeader::of(&block);
            let kept = !header.justify.signatures.is_pruned();
            proof.push(header);
            if kept {
                return Ok(proof);
            }
        }
        log::warn!(
            "no kept certificate within {} blocks after height {}; sending pruned blocks without a proof",
            CERTIFICATE_CHECKPOINT_INTERVAL,
            last.height.int()
        );
        Ok(Vec::new())
    }

    /// Get a chain of blocks starting from the specified tail block and going towards the newest block,
    /// up until the limit.
    ///
    /// If tail is None, then the chain starts from genesis instead.
    ///
    /// MIRASET PATCH #15: also stops before a block whose data would take the total past
    /// `byte_limit` (the first block is always returned), so a sync server never reads more
    /// than it can send.
    pub(crate) fn blocks_from_height_to_newest(
        &self,
        height: BlockHeight,
        limit: u32,
        byte_limit: u64,
    ) -> Result<Vec<Block>, BlockTreeError> {
        // MIRASET PATCH #12: `limit = 0` means no blocks. Upstream's `len == limit` checks never
        // matched 0, so it returned every block to the tip. Callers bound `limit` (the sync
        // server caps it at its own request limit) before this pre-allocation.
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut res = Vec::with_capacity(limit as usize);
        let mut bytes = ResponseBytes::new(byte_limit);

        // Get committed blocks starting from the specified height.
        let mut cursor = height;
        while let Some(block_hash) = self.0.block_at_height(cursor)? {
            let block =
                self.0
                    .block(&block_hash)?
                    .ok_or(BlockTreeError::BlockExpectedButNotFound {
                        block: block_hash.clone(),
                    })?;
            if !bytes.admit(&block) {
                return Ok(res);
            }
            res.push(block);
            cursor += 1;

            if res.len() == limit as usize {
                return Ok(res);
            }
        }

        // Get speculative blocks. MIRASET PATCH #10: from `height` on, like committed blocks.
        // Upstream started at the committed height whatever `height` was, so a client asking past
        // a speculative run longer than `limit` got the same known blocks back every time.
        let speculative_blocks = self
            .blocks_from_newest_to_committed()?
            .into_iter()
            .rev()
            .filter(|block| block.height >= height);
        for block in speculative_blocks {
            if !bytes.admit(&block) {
                break;
            }
            res.push(block);

            if res.len() == limit as usize {
                break;
            }
        }

        Ok(res)
    }

    /// Get a chain of blocks from the newest block up to (but not including) the highest committed block,
    /// or genesis.
    ///
    /// The returned chain goes from blocks of higher height (newest block) to blocks of lower height.
    fn blocks_from_newest_to_committed(&self) -> Result<Vec<Block>, BlockTreeError> {
        let mut res = Vec::new();
        if let Some(newest_block) = self.0.newest_block()? {
            let mut cursor = newest_block;
            loop {
                let block =
                    self.0
                        .block(&cursor)?
                        .ok_or(BlockTreeError::BlockExpectedButNotFound {
                            block: cursor.clone(),
                        })?;
                let block_justify = block.justify.clone();
                res.push(block);

                if let Some(highest_committed_block) = self.0.highest_committed_block()? {
                    if block_justify.block == highest_committed_block {
                        break;
                    }
                }

                if block_justify == PhaseCertificate::genesis_pc() {
                    break;
                }

                cursor = block_justify.block;
            }
        }

        Ok(res)
    }

    pub(crate) fn highest_committed_block_height(
        &self,
    ) -> Result<Option<BlockHeight>, BlockTreeError> {
        let highest_committed_block = self.highest_committed_block()?;
        if let Some(block) = highest_committed_block {
            Ok(self.block_height(&block)?)
        } else {
            Ok(None)
        }
    }

    /* ↓↓↓ Basic state getters ↓↓↓ */

    pub fn block(&self, block: &CryptoHash) -> Result<Option<Block>, BlockTreeError> {
        Ok(self.0.block(block)?)
    }

    pub fn block_height(&self, block: &CryptoHash) -> Result<Option<BlockHeight>, BlockTreeError> {
        Ok(self.0.block_height(block)?)
    }

    pub fn block_data_hash(
        &self,
        block: &CryptoHash,
    ) -> Result<Option<CryptoHash>, BlockTreeError> {
        Ok(self.0.block_data_hash(block)?)
    }

    pub fn block_justify(&self, block: &CryptoHash) -> Result<PhaseCertificate, BlockTreeError> {
        Ok(self.0.block_justify(block)?)
    }

    pub fn block_data_len(&self, block: &CryptoHash) -> Result<Option<DataLen>, BlockTreeError> {
        Ok(self.0.block_data_len(block)?)
    }

    pub fn block_data(&self, block: &CryptoHash) -> Result<Option<Data>, BlockTreeError> {
        Ok(self.0.block_data(block)?)
    }

    pub fn block_datum(&self, block: &CryptoHash, datum_index: u32) -> Option<Datum> {
        self.0.block_datum(block, datum_index)
    }

    pub fn block_at_height(
        &self,
        height: BlockHeight,
    ) -> Result<Option<CryptoHash>, BlockTreeError> {
        Ok(self.0.block_at_height(height)?)
    }

    pub fn children(&self, block: &CryptoHash) -> Result<ChildrenList, BlockTreeError> {
        Ok(self.0.children(block)?)
    }

    pub fn committed_app_state(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.0.committed_app_state(key)
    }

    pub fn pending_app_state_updates(
        &self,
        block: &CryptoHash,
    ) -> Result<Option<AppStateUpdates>, BlockTreeError> {
        Ok(self.0.pending_app_state_updates(block)?)
    }

    pub fn committed_validator_set(&self) -> Result<ValidatorSet, BlockTreeError> {
        Ok(self.0.committed_validator_set()?)
    }

    pub fn validator_set_updates_status(
        &self,
        block: &CryptoHash,
    ) -> Result<ValidatorSetUpdatesStatus, BlockTreeError> {
        Ok(self.0.validator_set_updates_status(block)?)
    }

    pub fn locked_pc(&self) -> Result<PhaseCertificate, BlockTreeError> {
        Ok(self.0.locked_pc()?)
    }

    pub fn highest_view_entered(&self) -> Result<ViewNumber, BlockTreeError> {
        Ok(self.0.highest_view_entered()?)
    }

    pub fn highest_pc(&self) -> Result<PhaseCertificate, BlockTreeError> {
        Ok(self.0.highest_pc()?)
    }

    pub fn highest_committed_block(&self) -> Result<Option<CryptoHash>, BlockTreeError> {
        Ok(self.0.highest_committed_block()?)
    }

    pub fn newest_block(&self) -> Result<Option<CryptoHash>, BlockTreeError> {
        Ok(self.0.newest_block()?)
    }

    pub fn highest_tc(&self) -> Result<Option<TimeoutCertificate>, BlockTreeError> {
        Ok(self.0.highest_tc()?)
    }

    pub fn previous_validator_set(&self) -> Result<ValidatorSet, BlockTreeError> {
        Ok(self.0.previous_validator_set()?)
    }

    pub fn validator_set_update_block_height(&self) -> Result<Option<BlockHeight>, BlockTreeError> {
        Ok(self.0.validator_set_update_block_height()?)
    }

    pub fn validator_set_update_complete(&self) -> Result<bool, BlockTreeError> {
        Ok(self.0.validator_set_update_complete()?)
    }

    pub fn validator_set_state(&self) -> Result<ValidatorSetState, BlockTreeError> {
        Ok(self.0.validator_set_state()?)
    }

    pub fn highest_view_voted(&self) -> Result<Option<ViewNumber>, BlockTreeError> {
        Ok(self.0.highest_view_phase_voted()?)
    }
}

/// MIRASET PATCH #15: running total of block data bytes in a sync response. The first block is
/// always admitted, so a single block larger than the limit can still be synced.
pub(crate) struct ResponseBytes {
    limit: u64,
    total: u64,
    blocks: usize,
}

impl ResponseBytes {
    pub(crate) fn new(limit: u64) -> Self {
        Self {
            limit,
            total: 0,
            blocks: 0,
        }
    }

    /// Count `block` in if it fits (or is the first); `false` means stop before it.
    pub(crate) fn admit(&mut self, block: &Block) -> bool {
        let size: u64 = block
            .data
            .vec()
            .iter()
            .map(|datum| datum.bytes().len() as u64)
            .sum();
        let total = self.total.saturating_add(size);
        if self.blocks > 0 && total > self.limit {
            return false;
        }
        self.total = total;
        self.blocks += 1;
        true
    }
}
