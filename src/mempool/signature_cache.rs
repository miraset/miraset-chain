//! Per-node cache of transactions whose signature verified (TODO 8.5.3, stress test 3 finding
//! 29).
//!
//! A transaction used to be verified up to three times on one node: at RPC admission, in the
//! leader's pre-pass when it built a block, and again when the node validated that block. The
//! cache records each transaction whose signature verified, keyed by
//! `Transaction::verified_digest`: the SHA-256 of its canonical bytes (signature included)
//! bound to the key it was verified against, so later checks on the same node skip it. The key
//! is part of the entry because a rotation (vault ADR-0021) changes which key authorizes an
//! address: an entry for the old key is never a hit once the new key is registered.
//!
//! Only verified transactions are ever recorded, and the key covers every byte the signature
//! check reads, so a cache hit can only skip a check that would pass: block validity does not
//! change. The cache is bounded; the oldest entries leave first, which only costs a re-check.
//!
//! Compute receipts use the same cache (review finding, 2026-12-05: each carries two hybrid
//! signatures, verified at admission and again in every block execution). Their entries are
//! keyed by `ComputeReceipt::verified_digest`, which also covers the two keys checked against
//! and has its own domain, so it never equals a transaction digest.

use crate::core::types::{ComputeReceipt, NetworkId, Transaction};
use crate::crypto::PqPublicKey;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

/// Identity of a verified signature: `Transaction::verified_digest` or
/// `ComputeReceipt::verified_digest`.
pub type TxDigest = [u8; 32];

/// Entries kept: several times the mempool (20 000 transactions) plus the blocks in flight.
/// About 100 000 × 32 bytes plus set overhead, ≈ 8 MB.
pub const SIGNATURE_CACHE_CAPACITY: usize = 100_000;

#[derive(Debug, Default)]
struct Entries {
    digests: HashSet<TxDigest>,
    /// Insertion order, for eviction.
    order: VecDeque<TxDigest>,
}

/// Shared, bounded set of verified transaction digests. Cloning shares the same cache.
///
/// Digests include the network id the signature was checked for (TX:SIGN:v3), so an entry
/// recorded on one network is never a hit on another, even if a cache were shared.
#[derive(Clone, Debug)]
pub struct SignatureCache {
    entries: Arc<Mutex<Entries>>,
    capacity: usize,
}

impl Default for SignatureCache {
    fn default() -> Self {
        Self::with_capacity(SIGNATURE_CACHE_CAPACITY)
    }
}

impl SignatureCache {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: Arc::default(),
            capacity: capacity.max(1),
        }
    }

    /// Record `tx`, whose signature the caller has just verified for `network` with
    /// `registered` as its sender's registered key.
    pub fn record_verified(
        &self,
        tx: &Transaction,
        network: NetworkId,
        registered: Option<&PqPublicKey>,
    ) {
        if let Some(digest) = tx.verified_digest(network, registered) {
            self.insert_verified([digest]);
        }
    }

    /// Record digests of transactions whose signature the caller has just verified.
    pub fn insert_verified(&self, verified: impl IntoIterator<Item = TxDigest>) {
        let mut entries = self.lock();
        for digest in verified {
            if entries.digests.insert(digest) {
                entries.order.push_back(digest);
            }
        }
        while entries.digests.len() > self.capacity {
            let Some(oldest) = entries.order.pop_front() else {
                break;
            };
            entries.digests.remove(&oldest);
        }
    }

    /// For each digest, whether it is recorded (`None`, no canonical encoding, is never).
    pub fn contains_each(&self, digests: &[Option<TxDigest>]) -> Vec<bool> {
        let entries = self.lock();
        digests
            .iter()
            .map(|digest| digest.is_some_and(|d| entries.digests.contains(&d)))
            .collect()
    }

    /// Verify the coordinator and worker signatures of `receipt` for `network` against the
    /// given keys, unless this node already verified the same receipt against the same keys;
    /// a receipt that verifies is recorded. The same result as calling
    /// `ComputeReceipt::verify_signature` and `verify_worker_signature`, in that order.
    pub fn verify_receipt(
        &self,
        receipt: &ComputeReceipt,
        network: NetworkId,
        coordinator_key: &PqPublicKey,
        worker_key: &PqPublicKey,
    ) -> Result<(), &'static str> {
        let digest = receipt.verified_digest(network, coordinator_key, worker_key);
        if let Some(digest) = digest
            && self.lock().digests.contains(&digest)
        {
            return Ok(());
        }
        receipt.verify_signature(network, coordinator_key)?;
        receipt.verify_worker_signature(worker_key, network)?;
        self.insert_verified(digest);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.lock().digests.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Entries> {
        // Every mutation completes before the guard drops, so a poisoned lock is consistent.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NET: NetworkId = NetworkId::from_bytes([1; 32]);

    fn tx(nonce: u64) -> Transaction {
        Transaction::new("alice", nonce, "bob", 1, 1)
    }

    fn key(seed: u8) -> PqPublicKey {
        crate::crypto::PqSigningKey::from_seed(&[seed; 32])
            .public_key()
            .clone()
    }

    /// `tx`'s identity as verified against the registered key `key(7)`.
    fn digest(tx: &Transaction) -> Option<TxDigest> {
        tx.verified_digest(NET, Some(&key(7)))
    }

    #[test]
    fn test_recorded_transactions_hit_and_others_miss() {
        let cache = SignatureCache::default();
        cache.record_verified(&tx(0), NET, Some(&key(7)));
        let digests = [digest(&tx(0)), digest(&tx(1)), None];
        assert_eq!(cache.contains_each(&digests), [true, false, false]);
        // The same transaction checked against another key (a rotation, vault ADR-0021), or
        // with no key at all, is not a hit.
        assert_eq!(
            cache.contains_each(&[tx(0).verified_digest(NET, Some(&key(8)))]),
            [false]
        );
        assert_eq!(tx(0).verified_digest(NET, None), None);
        // A changed copy of a recorded transaction is another digest.
        let mut changed = tx(0);
        changed.amount += 1;
        assert_eq!(cache.contains_each(&[digest(&changed)]), [false]);
    }

    #[test]
    fn test_oldest_entries_leave_first_at_capacity() {
        let cache = SignatureCache::with_capacity(2);
        for nonce in 0..3 {
            cache.record_verified(&tx(nonce), NET, Some(&key(7)));
        }
        assert_eq!(cache.len(), 2);
        let digests: Vec<_> = (0..3).map(|n| digest(&tx(n))).collect();
        assert_eq!(cache.contains_each(&digests), [false, true, true]);
        // Re-recording an entry does not duplicate it in the eviction order.
        cache.record_verified(&tx(2), NET, Some(&key(7)));
        assert_eq!(cache.len(), 2);
    }

    /// A receipt signed by coordinator `[8; 32]` and worker `[9; 32]` for `NET`.
    fn signed_receipt() -> (ComputeReceipt, PqPublicKey, PqPublicKey) {
        let coordinator = crate::crypto::PqSigningKey::from_seed(&[8; 32]);
        let worker = crate::crypto::PqSigningKey::from_seed(&[9; 32]);
        let mut receipt = ComputeReceipt::new("task", "client", "worker", "c", "m", "p", 1, 1, 1);
        receipt.sign_with(&coordinator, NET);
        receipt.sign_as_worker(&worker, NET);
        (
            receipt,
            coordinator.public_key().clone(),
            worker.public_key().clone(),
        )
    }

    #[test]
    fn test_receipts_are_verified_once_per_keys_and_forgeries_still_fail() {
        let cache = SignatureCache::default();
        let (receipt, coordinator, worker) = signed_receipt();
        assert_eq!(
            cache.verify_receipt(&receipt, NET, &coordinator, &worker),
            Ok(())
        );
        assert_eq!(cache.len(), 1);
        // A hit for the same keys; nothing new is recorded.
        assert_eq!(
            cache.verify_receipt(&receipt, NET, &coordinator, &worker),
            Ok(())
        );
        assert_eq!(cache.len(), 1);
        // Swapped keys, another network or a changed field are other entries and are checked.
        assert!(
            cache
                .verify_receipt(&receipt, NET, &worker, &coordinator)
                .is_err()
        );
        let other = NetworkId::from_bytes([2; 32]);
        assert!(
            cache
                .verify_receipt(&receipt, other, &coordinator, &worker)
                .is_err()
        );
        let mut changed = receipt.clone();
        changed.tokens_computed += 1;
        assert!(
            cache
                .verify_receipt(&changed, NET, &coordinator, &worker)
                .is_err()
        );
        assert_eq!(cache.len(), 1);
    }
}
