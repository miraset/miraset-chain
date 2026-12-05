//! Parallel transaction signature checks (TODO 8.5.3 stress test, finding 21).
//!
//! The stress test showed per-transaction CPU on one thread as the throughput ceiling: the
//! leader and every replica verified each signature serially inside block execution. Signature
//! checks are independent of chain state, so they run here across threads before execution,
//! and execution then skips the transactions found valid.
//!
//! Both passes consult the node's verified-signature cache first (`mempool::SignatureCache`,
//! filled by RPC admission and by these passes), so a transaction is verified once per node:
//! the leader skips what admission verified, and a validator skips what it already saw.
//!
//! Validity does not change: a transaction with a bad signature still fails exactly where it
//! failed before (validators refuse the block; the leader evicts the candidate), because only
//! transactions whose signature verified are ever exempted from the inline check.

use super::MirasetApp;
use crate::core::types::{NetworkId, Transaction};
use crate::crypto::PqPublicKey;
use crate::mempool::{SignatureCache, TxDigest};
use hotstuff_rs::block_tree::accessors::app::AppBlockTreeView;
use hotstuff_rs::block_tree::pluggables::KVStore;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Most threads one batch uses. Five validators share the measurement host's 16 cores, and the
/// node has other work (RPC admission, storage); more threads past this gained little.
const MAX_THREADS: usize = 8;
/// Smallest batch handed to a thread; below this, spawning costs more than it saves.
const MIN_PER_THREAD: usize = 256;

/// How block execution treats transaction signatures.
#[derive(Clone, Debug, Default)]
pub(super) enum SignatureCheck {
    /// Verify every signature inline (the behaviour without a pre-pass).
    #[default]
    Inline,
    /// Transactions with these digests were verified; any other is verified inline.
    Verified(Arc<HashSet<TxDigest>>),
    /// The block was synced without its witness (validators drop old witnesses): there is
    /// nothing to verify, and the certificates on the block vouch for it. Never for a live
    /// proposal (`MirasetApp::decode_proposed_payload`).
    Detached,
}

impl SignatureCheck {
    /// Whether signatures are absent and must not be checked (receipts included).
    pub(super) fn is_detached(&self) -> bool {
        matches!(self, Self::Detached)
    }

    /// Whether `tx` still needs its signature checked inline.
    pub(super) fn needs_check(&self, tx: &Transaction, network: NetworkId) -> bool {
        match self {
            Self::Inline => true,
            Self::Detached => false,
            Self::Verified(set) => tx
                .canonical_digest(network)
                .is_none_or(|d| !set.contains(&d)),
        }
    }
}

/// Keys the chain holds for the senders of transactions that do not carry their own key
/// (`docs/adr/proposal-post-quantum-signatures.md` P2). Read once, before the parallel pass.
pub(super) type RegisteredKeys = HashMap<String, PqPublicKey>;

/// The registered keys of the senders in `txs` that do not carry a key, read from `tree`.
pub(super) fn registered_keys<K: KVStore>(
    tree: &AppBlockTreeView<'_, K>,
    txs: &[Transaction],
) -> RegisteredKeys {
    txs.iter()
        .filter(|tx| tx.pubkey.is_empty())
        .filter_map(|tx| {
            MirasetApp::read_public_key(tree, &tx.sender).map(|key| (tx.sender.clone(), key))
        })
        .collect()
}

/// What a signature check outside execution found.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Valid,
    Invalid,
    /// The transaction carries no key and its sender has none registered in committed state:
    /// only execution can tell (an earlier transaction in the block may register it).
    Unresolved,
}

fn check(tx: &Transaction, network: NetworkId, keys: &RegisteredKeys) -> Outcome {
    let registered = keys.get(&tx.sender);
    if tx.pubkey.is_empty() && registered.is_none() {
        return Outcome::Unresolved;
    }
    if tx.verify_signature(network, registered).is_ok() {
        Outcome::Valid
    } else {
        Outcome::Invalid
    }
}

/// Digests of the transactions in a proposed block whose signatures verify; `None` if any
/// signature that could be checked is invalid (validators then refuse the block). Transactions
/// in `cache` are skipped; the rest are verified across threads and the valid ones recorded in
/// `cache`. A transaction left out of the set is checked inline by execution.
pub(super) fn verified_block(
    cache: &SignatureCache,
    txs: &[Transaction],
    network: NetworkId,
    keys: &RegisteredKeys,
) -> Option<Arc<HashSet<TxDigest>>> {
    let (verified, any_invalid) = verify_uncached(cache, txs, network, keys);
    (!any_invalid).then_some(verified)
}

/// Digests of the `pending` transactions whose signature verifies: cached ones directly, the
/// rest verified across threads (and the valid ones recorded in `cache`). The leader builds a
/// block against this set; anything outside it is checked inline.
pub(super) fn verified_pending(
    cache: &SignatureCache,
    pending: &[Transaction],
    network: NetworkId,
    keys: &RegisteredKeys,
) -> Arc<HashSet<TxDigest>> {
    verify_uncached(cache, pending, network, keys).0
}

/// The verified digests of `txs`, and whether any checked signature was invalid. Each
/// transaction's signature stands on its own: the valid ones are recorded even when another
/// fails, so a proposal re-sent with one forgery does not cost the whole pass again.
fn verify_uncached(
    cache: &SignatureCache,
    txs: &[Transaction],
    network: NetworkId,
    keys: &RegisteredKeys,
) -> (Arc<HashSet<TxDigest>>, bool) {
    let digests = parallel_map(txs, |tx| tx.canonical_digest(network));
    let cached = cache.contains_each(&digests);
    let mut verified: HashSet<TxDigest> = digests
        .iter()
        .zip(&cached)
        .filter_map(|(digest, hit)| digest.filter(|_| *hit))
        .collect();
    let unchecked: Vec<(Option<TxDigest>, &Transaction)> = digests
        .iter()
        .zip(&cached)
        .zip(txs)
        .filter(|((_, hit), _)| !**hit)
        .map(|((digest, _), tx)| (*digest, tx))
        .collect();
    let outcomes = parallel_map(&unchecked, |(_, tx)| check(tx, network, keys));
    let any_invalid = outcomes.contains(&Outcome::Invalid);
    let newly: Vec<TxDigest> = unchecked
        .iter()
        .zip(&outcomes)
        .filter_map(|((digest, _), outcome)| digest.filter(|_| *outcome == Outcome::Valid))
        .collect();
    cache.insert_verified(newly.iter().copied());
    verified.extend(newly);
    (Arc::new(verified), any_invalid)
}

/// `items.iter().map(f)` across up to [`MAX_THREADS`] scoped threads, in order.
fn parallel_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(MAX_THREADS);
    let chunk = items.len().div_ceil(threads).max(MIN_PER_THREAD);
    if items.len() <= chunk {
        return items.iter().map(&f).collect();
    }
    std::thread::scope(|scope| {
        let workers: Vec<_> = items
            .chunks(chunk)
            .map(|part| scope.spawn(|| part.iter().map(&f).collect::<Vec<R>>()))
            .collect();
        workers
            .into_iter()
            // A worker's panic is re-raised here, as it would have been inline.
            .flat_map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|p| std::panic::resume_unwind(p))
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::PqSigningKey;

    const CHAIN: NetworkId = NetworkId::from_bytes([0x13; 32]);
    const OTHER_NETWORK: NetworkId = NetworkId::from_bytes([0x14; 32]);

    /// A transfer signed by the key of `seed`, carrying the public key.
    fn signed(seed: u8, nonce: u64) -> Transaction {
        signed_by(&PqSigningKey::from_seed(&[seed; 32]), nonce, true)
    }

    fn signed_by(key: &PqSigningKey, nonce: u64, include_pubkey: bool) -> Transaction {
        let mut tx = Transaction::new(key.address(), nonce, "bob", 1, 1);
        tx.sign_with(key, CHAIN, include_pubkey);
        tx
    }

    /// The validator's pass with no registered keys: whether the block's signatures hold.
    fn all_valid(cache: &SignatureCache, txs: &[Transaction], network: NetworkId) -> bool {
        verified_block(cache, txs, network, &RegisteredKeys::new()).is_some()
    }

    fn pending(
        cache: &SignatureCache,
        txs: &[Transaction],
        network: NetworkId,
    ) -> Arc<HashSet<TxDigest>> {
        verified_pending(cache, txs, network, &RegisteredKeys::new())
    }

    #[test]
    fn test_parallel_map_keeps_order_across_threads() {
        let items: Vec<u32> = (0..5_000).collect();
        assert_eq!(
            parallel_map(&items, |x| x * 2),
            items.iter().map(|x| x * 2).collect::<Vec<_>>()
        );
        assert!(parallel_map(&[] as &[u32], |x| *x).is_empty());
    }

    #[test]
    fn test_parallel_map_at_the_thread_split_boundary() {
        for len in [
            MIN_PER_THREAD - 1,
            MIN_PER_THREAD,
            MIN_PER_THREAD + 1,
            2 * MIN_PER_THREAD + 1,
        ] {
            let items: Vec<usize> = (0..len).collect();
            assert_eq!(parallel_map(&items, |x| *x), items, "len {len}");
        }
    }

    /// Cost of the signature passes on a full pool, uncached and cached (run with `--release --ignored`).
    #[test]
    #[ignore = "timing; run in release"]
    fn bench_signature_passes_on_a_full_pool() {
        let txs: Vec<Transaction> = (0..20_000u64).map(|n| signed((n % 200) as u8, n)).collect();
        let start = std::time::Instant::now();
        assert!(all_valid(&SignatureCache::default(), &txs, CHAIN));
        eprintln!(
            "validator pass over 20 000, uncached: {:?}",
            start.elapsed()
        );
        let cache = SignatureCache::default();
        let start = std::time::Instant::now();
        let set = pending(&cache, &txs, CHAIN);
        eprintln!("leader pre-pass, uncached: {:?}", start.elapsed());
        assert_eq!(set.len(), 20_000);
        let start = std::time::Instant::now();
        let _ = pending(&cache, &txs, CHAIN);
        eprintln!("leader pre-pass, all cached: {:?}", start.elapsed());
        let start = std::time::Instant::now();
        assert!(all_valid(&cache, &txs, CHAIN));
        eprintln!(
            "validator pass over 20 000, all cached: {:?}",
            start.elapsed()
        );
    }

    #[test]
    fn test_one_bad_signature_anywhere_fails_the_batch() {
        let cache = SignatureCache::default();
        let mut txs: Vec<Transaction> = (0..1_000).map(|n| signed(3, n)).collect();
        txs[777].amount += 1; // signature no longer covers the contents
        assert!(!all_valid(&cache, &txs, CHAIN));
        assert_eq!(
            cache.len(),
            999,
            "the ones that verified are recorded, the forgery is not"
        );
        assert!(
            !all_valid(&cache, &txs, CHAIN),
            "the forgery still fails when the rest is cached"
        );
        txs[777] = signed(3, 777);
        assert!(all_valid(&cache, &txs, CHAIN));
        assert_eq!(cache.len(), 1_000);
    }

    #[test]
    fn test_cached_transactions_are_not_verified_again_but_forgeries_still_fail() {
        let cache = SignatureCache::default();
        let good = signed(5, 0);
        cache.record_verified(&good, CHAIN);
        let mut forged = signed(5, 1);
        forged.amount += 1;
        assert!(all_valid(&cache, std::slice::from_ref(&good), CHAIN));
        assert!(!all_valid(&cache, &[good.clone(), forged.clone()], CHAIN));
        // A tampered copy of a cached transaction is not a hit.
        let mut tampered = good.clone();
        tampered.amount += 1;
        assert!(!all_valid(&cache, &[tampered], CHAIN));
    }

    /// A block carrying a transaction signed for another network fails validation, not only
    /// admission (TX:SIGN:v3): both the batch pass and the leader's pre-pass refuse it.
    #[test]
    fn test_a_transaction_signed_for_another_network_fails_the_block() {
        let cache = SignatureCache::default();
        let txs = vec![signed(6, 0), signed(6, 1)];
        assert!(!all_valid(&cache, &txs, OTHER_NETWORK));
        assert!(pending(&cache, &txs, OTHER_NETWORK).is_empty());
        assert!(
            cache.is_empty(),
            "nothing verified for the wrong network is cached"
        );
        assert!(all_valid(&cache, &txs, CHAIN));
        // Entries are bound to the network: what verified for CHAIN is no hit for another one,
        // even through one shared cache (security review, opencode/Kimi, 2026-11-28).
        assert_eq!(cache.len(), 2);
        assert!(!all_valid(&cache, &txs, OTHER_NETWORK));
        let check = SignatureCheck::Verified(pending(&cache, &txs, CHAIN));
        assert!(!check.needs_check(&txs[0], CHAIN));
        assert!(check.needs_check(&txs[0], OTHER_NETWORK));
    }

    #[test]
    fn test_verified_pending_exempts_only_transactions_that_verified() {
        let cache = SignatureCache::default();
        let good = signed(4, 0);
        let admitted = signed(4, 2);
        cache.record_verified(&admitted, CHAIN); // as RPC admission does
        let mut forged = signed(4, 1);
        forged.amount += 1;
        let set = pending(
            &cache,
            &[good.clone(), forged.clone(), admitted.clone()],
            CHAIN,
        );
        let check = SignatureCheck::Verified(set);
        assert!(!check.needs_check(&good, CHAIN));
        assert!(!check.needs_check(&admitted, CHAIN));
        assert!(
            check.needs_check(&forged, CHAIN),
            "a bad signature is never exempted"
        );
        assert_eq!(
            cache.len(),
            2,
            "the newly verified one is recorded, the forgery is not"
        );
    }

    /// A transaction without a key whose sender has none committed is left to execution (an
    /// earlier transaction in the block may register it): not a reason to refuse the block,
    /// and not exempted from the inline check either.
    #[test]
    fn test_a_transaction_without_a_resolvable_key_is_left_to_execution() {
        let cache = SignatureCache::default();
        let key = PqSigningKey::from_seed(&[9; 32]);
        let first = signed_by(&key, 0, true);
        let second = signed_by(&key, 1, false);
        let txs = [first.clone(), second.clone()];
        let set = verified_block(&cache, &txs, CHAIN, &RegisteredKeys::new())
            .expect("an unresolved key does not fail the block");
        assert!(set.contains(&first.canonical_digest(CHAIN).unwrap()));
        assert!(!set.contains(&second.canonical_digest(CHAIN).unwrap()));
        let check = SignatureCheck::Verified(set);
        assert!(check.needs_check(&second, CHAIN));
        assert_eq!(cache.len(), 1, "only the checked signature is cached");
    }

    /// With the sender's key registered, a keyless transaction verifies in the pre-pass, and a
    /// forged one fails the block as any bad signature does.
    #[test]
    fn test_a_keyless_transaction_verifies_against_the_registered_key() {
        let cache = SignatureCache::default();
        let key = PqSigningKey::from_seed(&[10; 32]);
        let keys: RegisteredKeys = [(key.address(), key.public_key().clone())].into();
        let good = signed_by(&key, 1, false);
        let set = verified_block(&cache, std::slice::from_ref(&good), CHAIN, &keys)
            .expect("valid signature");
        assert!(set.contains(&good.canonical_digest(CHAIN).unwrap()));
        let mut forged = signed_by(&key, 2, false);
        forged.amount += 1;
        assert!(verified_block(&cache, &[forged], CHAIN, &keys).is_none());
        // A registered key for another address does not stand in for the sender's.
        let other = PqSigningKey::from_seed(&[11; 32]);
        let wrong: RegisteredKeys = [(key.address(), other.public_key().clone())].into();
        let later = signed_by(&key, 3, false);
        assert!(verified_block(&SignatureCache::default(), &[later], CHAIN, &wrong).is_none());
    }
}
