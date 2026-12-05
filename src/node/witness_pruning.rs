//! Witness retention (owner decision 2026-12-05): a validator keeps the signatures of committed
//! blocks for a window, then drops them. What stays is what proves that a transaction happened
//! and that the chain of blocks is right: every block's header and certificate, and its body
//! (transactions and receipts without signatures, the state root, and the witness root that
//! commits to the dropped signatures). The block hash commits to the body, so the chain stays
//! verifiable; block sync serves bodies alone and peers accept them
//! (`MirasetApp::decode_proposed_payload`).
//!
//! A block's data is two items, body and witness (`BlockPayload`). Dropping the witness rewrites
//! the block's data length to 1 and deletes item 1, in one write. Only committed blocks are
//! touched, and only in height order, so a single height records the progress.

use crate::core::types::BlockPayload;
use hotstuff_rs::block_tree::pluggables::{KVGet, KVStore, WriteBatch};
use hotstuff_rs::block_tree::variables::{BLOCK_DATA, BLOCK_DATA_LEN, BLOCKS, concat};

use hotstuff_rs::types::data_types::{BlockHeight, CryptoHash};
use std::time::Duration;

/// Highest block height whose witness was dropped (u64 big-endian). Outside the block tree's
/// key space and the app state, so it is not part of any commitment.
pub const WITNESS_PRUNED_HEIGHT_KEY: &[u8] = b"meta:witness_pruned_height";
/// Index of the witness among a block's data items.
const WITNESS_INDEX: u32 = 1;
/// Most blocks one pass prunes, so one write stays small and the commit path is not held up.
pub const MAX_BLOCKS_PER_PASS: u64 = 256;

/// What one pruning pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Blocks whose witness this pass dropped.
    pub pruned: u64,
    /// Highest height now covered (`None` before any block was covered).
    pub pruned_height: Option<u64>,
}

/// The highest height whose witness was dropped, if any.
pub fn pruned_height<K: KVGet>(store: &K) -> Option<u64> {
    let bytes = store.get(WITNESS_PRUNED_HEIGHT_KEY)?;
    Some(u64::from_be_bytes(bytes.as_slice().try_into().ok()?))
}

/// Drop the witnesses of committed blocks stamped more than `retention` before the highest
/// committed block, at most [`MAX_BLOCKS_PER_PASS`] of them, oldest first. Stops at the first
/// block still inside the window, or one it cannot read.
pub fn prune_witnesses<K: KVStore>(store: &mut K, retention: Duration) -> PruneReport {
    let start = pruned_height(store);
    let mut report = PruneReport {
        pruned: 0,
        pruned_height: start,
    };
    let Some((tip_height, tip_time_ms)) = committed_tip(store) else {
        return report;
    };
    let retention_ms = u64::try_from(retention.as_millis()).unwrap_or(u64::MAX);
    let Some(cutoff_ms) = tip_time_ms.checked_sub(retention_ms) else {
        return report;
    };
    let first = start.map_or(0, |h| h.saturating_add(1));
    let last = tip_height.min(first.saturating_add(MAX_BLOCKS_PER_PASS - 1));
    let mut batch = K::WriteBatch::new();
    for height in first..=last {
        let Some(block) = store
            .block_at_height(BlockHeight::new(height))
            .ok()
            .flatten()
        else {
            break;
        };
        let Some(len) = store.block_data_len(&block).ok().flatten() else {
            break;
        };
        if len.int() > WITNESS_INDEX {
            let Some(time_ms) = block_time_ms(store, &block) else {
                break;
            };
            if time_ms >= cutoff_ms {
                break;
            }
            drop_witness(&mut batch, &block);
            report.pruned += 1;
        }
        report.pruned_height = Some(height);
    }
    if report.pruned_height != start
        && let Some(height) = report.pruned_height
    {
        batch.set(WITNESS_PRUNED_HEIGHT_KEY, &height.to_be_bytes());
        store.write(batch);
    }
    report
}

/// Height and timestamp of the highest committed block.
fn committed_tip<K: KVGet>(store: &K) -> Option<(u64, u64)> {
    let block = store.highest_committed_block().ok()??;
    let height = store.block_height(&block).ok()??;
    Some((height.int(), block_time_ms(store, &block)?))
}

/// The proposer timestamp in a block's body.
fn block_time_ms<K: KVGet>(store: &K, block: &CryptoHash) -> Option<u64> {
    let body = store.block_datum(block, 0)?;
    BlockPayload::from_bytes(body.bytes())
        .ok()
        .map(|payload| payload.timestamp_ms)
}

/// Rewrite `block`'s data to its body alone: data length 1, item 1 deleted. Keys and value
/// encodings follow `hotstuff_rs::block_tree::variables` (borsh: `u32` little-endian).
fn drop_witness<W: WriteBatch>(batch: &mut W, block: &CryptoHash) {
    let prefix = concat(&BLOCKS, &block.bytes());
    batch.set(
        &concat(&prefix, &BLOCK_DATA_LEN),
        &WITNESS_INDEX.to_le_bytes(),
    );
    let data_prefix = concat(&prefix, &BLOCK_DATA);
    batch.delete(&concat(&data_prefix, &WITNESS_INDEX.to_le_bytes()));
}
