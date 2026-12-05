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
use std::time::{Duration, Instant};

/// Highest block height whose witness was dropped (u64 big-endian). Outside the block tree's
/// key space and the app state, so it is not part of any commitment.
pub const WITNESS_PRUNED_HEIGHT_KEY: &[u8] = b"meta:witness_pruned_height";
/// Index of the witness among a block's data items.
const WITNESS_INDEX: u32 = 1;
/// Most blocks one pass prunes, so one write stays small and the commit path is not held up.
pub const MAX_BLOCKS_PER_PASS: u64 = 256;

/// Least time between two pruning passes the commit hook starts: a pass reads the tip's body,
/// which may be megabytes, so it does not run on every commit.
pub const MIN_PASS_INTERVAL: Duration = Duration::from_secs(1);

/// Runs pruning passes from the commit hook, at most one per [`MIN_PASS_INTERVAL`].
pub struct WitnessPruner<K: KVStore> {
    store: K,
    retention: Duration,
    last_pass: Option<Instant>,
}

impl<K: KVStore> WitnessPruner<K> {
    pub fn new(store: K, retention: Duration) -> Self {
        Self {
            store,
            retention,
            last_pass: None,
        }
    }

    /// Run a pass unless one ran within [`MIN_PASS_INTERVAL`]; `None` when skipped.
    pub fn on_commit(&mut self, now: Instant) -> Option<PruneReport> {
        if self
            .last_pass
            .is_some_and(|last| now.duration_since(last) < MIN_PASS_INTERVAL)
        {
            return None;
        }
        self.last_pass = Some(now);
        let report = prune_witnesses(&mut self.store, self.retention);
        if report.pruned > 0 {
            tracing::debug!(
                pruned = report.pruned,
                height = report.pruned_height,
                "dropped block witnesses past the retention window"
            );
        }
        Some(report)
    }
}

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
    BlockPayload::peek_timestamp_ms(body.bytes())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::MemKVStore;
    use borsh::BorshSerialize;
    use hotstuff_rs::block_tree::variables::{
        BLOCK_AT_HEIGHT, BLOCK_HEIGHT, HIGHEST_COMMITTED_BLOCK,
    };
    use hotstuff_rs::types::data_types::DataLen;

    const SECOND_MS: u64 = 1_000;

    fn hash_of(height: u64) -> CryptoHash {
        let mut bytes = [0u8; 32];
        bytes[..8].copy_from_slice(&height.to_be_bytes());
        CryptoHash::new(bytes)
    }

    /// Store committed blocks 0..n, block h stamped `h` seconds, each with body and witness,
    /// laid out as hotstuff_rs's `set_block`, `set_block_at_height` and
    /// `set_highest_committed_block` write them (borsh values).
    fn chain(n: u64) -> MemKVStore {
        let mut store = MemKVStore::new();
        let mut batch = <MemKVStore as KVStore>::WriteBatch::new();
        for height in 0..n {
            let hash = hash_of(height);
            let prefix = concat(&BLOCKS, &hash.bytes());
            let body = BlockPayload::new(Vec::new(), Vec::new())
                .with_timestamp_ms(height * SECOND_MS)
                .to_bytes();
            batch.set(
                &concat(&prefix, &BLOCK_HEIGHT),
                &BlockHeight::new(height).try_to_vec().unwrap(),
            );
            batch.set(
                &concat(&prefix, &BLOCK_DATA_LEN),
                &DataLen::new(2).try_to_vec().unwrap(),
            );
            let data = concat(&prefix, &BLOCK_DATA);
            batch.set(&concat(&data, &0u32.try_to_vec().unwrap()), &body);
            batch.set(&concat(&data, &1u32.try_to_vec().unwrap()), b"witness");
            batch.set(
                &concat(&BLOCK_AT_HEIGHT, &BlockHeight::new(height).to_le_bytes()),
                &hash.try_to_vec().unwrap(),
            );
        }
        batch.set(
            &HIGHEST_COMMITTED_BLOCK,
            &hash_of(n - 1).try_to_vec().unwrap(),
        );
        store.write(batch);
        store
    }

    fn items(store: &MemKVStore, height: u64) -> (u32, bool) {
        let hash = hash_of(height);
        let len = store.block_data_len(&hash).unwrap().unwrap().int();
        (len, store.block_datum(&hash, 1).is_some())
    }

    #[test]
    fn test_drops_witnesses_before_the_cutoff_and_keeps_bodies() {
        let mut store = chain(10);
        // Tip at 9 s, retention 3 s: cutoff 6 s; blocks 0..=5 are older.
        let report = prune_witnesses(&mut store, Duration::from_secs(3));
        assert_eq!(
            report,
            PruneReport {
                pruned: 6,
                pruned_height: Some(5)
            }
        );
        assert_eq!(pruned_height(&store), Some(5));
        for height in 0..=5 {
            assert_eq!(items(&store, height), (1, false), "height {height}");
            let data = store.block_data(&hash_of(height)).unwrap().unwrap();
            assert_eq!(data.vec().len(), 1);
            assert!(BlockPayload::from_data_items(data.vec()[0].bytes(), None).is_ok());
        }
        for height in 6..10 {
            assert_eq!(items(&store, height), (2, true), "height {height}");
        }
        // Nothing new is old enough: no write.
        assert_eq!(
            prune_witnesses(&mut store, Duration::from_secs(3)),
            PruneReport {
                pruned: 0,
                pruned_height: Some(5)
            }
        );
    }

    #[test]
    fn test_retention_zero_keeps_only_the_tip() {
        let mut store = chain(4);
        let report = prune_witnesses(&mut store, Duration::ZERO);
        assert_eq!(report.pruned_height, Some(2));
        assert_eq!(items(&store, 3), (2, true));
    }

    #[test]
    fn test_a_window_longer_than_the_chain_prunes_nothing() {
        let mut store = chain(4);
        let report = prune_witnesses(&mut store, Duration::from_secs(3_600));
        assert_eq!(report, PruneReport::default());
        assert_eq!(pruned_height(&store), None);
    }

    #[test]
    fn test_a_pass_is_capped_and_the_next_resumes() {
        let total = MAX_BLOCKS_PER_PASS + 20;
        let mut store = chain(total);
        let first = prune_witnesses(&mut store, Duration::from_secs(1));
        assert_eq!(first.pruned, MAX_BLOCKS_PER_PASS);
        assert_eq!(first.pruned_height, Some(MAX_BLOCKS_PER_PASS - 1));
        let second = prune_witnesses(&mut store, Duration::from_secs(1));
        // Tip at total-1 s, cutoff total-2 s: blocks up to total-3 are older.
        assert_eq!(second.pruned_height, Some(total - 3));
        assert_eq!(second.pruned, total - 2 - MAX_BLOCKS_PER_PASS);
        assert_eq!(items(&store, total - 2), (2, true));
    }

    #[test]
    fn test_the_driver_runs_at_most_once_per_interval() {
        let mut pruner = WitnessPruner::new(chain(4), Duration::ZERO);
        let now = Instant::now();
        assert!(pruner.on_commit(now).is_some());
        assert!(pruner.on_commit(now + MIN_PASS_INTERVAL / 2).is_none());
        assert!(pruner.on_commit(now + MIN_PASS_INTERVAL).is_some());
    }
}
