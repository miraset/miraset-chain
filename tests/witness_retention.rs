//! Witness retention (owner decision 2026-12-05): validators drop the signatures of committed
//! blocks past a window and keep bodies and headers. Since vault ADR-0020 (`hotstuff_rs` patch
//! #26) they also drop the signatures of those blocks' parent certificates, except every 256th.
//! A pruned node keeps running, its blocks still prove which transactions happened, and a
//! validator that was behind syncs the pruned blocks from it (through header-chain proofs) and
//! reaches the same state.

use hotstuff_rs::block_tree::pluggables::{KVGet, KVStore};
use miraset_chain::core::types::{BlockPayload, Transaction};
use miraset_chain::crypto::PqSigningKey;
use miraset_chain::mempool::Mempool;
use miraset_chain::network::{ChannelNetwork, ChannelNetworkHub};
use miraset_chain::node::witness_pruning::pruned_height;
use miraset_chain::node::{MirasetNode, NodeConfig, init_genesis};
use miraset_chain::storage::MemKVStore;
use std::thread;
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(50);
const FUNDS: u64 = 1_000_000;
const TRANSFERS: u64 = 5;
/// The shortest retention a node accepts: one view time (the default, 2 s).
const RETENTION: Duration = Duration::from_secs(2);

type Node = MirasetNode<MemKVStore, ChannelNetwork>;

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < TIMEOUT, "timed out: {what}");
        thread::sleep(POLL);
    }
}

fn sender() -> PqSigningKey {
    PqSigningKey::from_seed(&[70u8; 32])
}

fn start(
    key: &PqSigningKey,
    validators: &[(miraset_chain::crypto::PqPublicKey, u64)],
    hub: &ChannelNetworkHub,
    retention: Option<Duration>,
) -> (Node, MemKVStore) {
    let kv = MemKVStore::new();
    let funded = sender().address();
    init_genesis(kv.clone(), validators, &[(funded.as_str(), FUNDS)]);
    let config = NodeConfig {
        witness_retention: retention,
        ..NodeConfig::devnet(key.clone())
    };
    let network = ChannelNetwork::new(key.public_key().validator_id(), hub.clone());
    let node = MirasetNode::start(config, kv.clone(), network, Mempool::new());
    (node, kv)
}

/// Submit `TRANSFERS` transfers from the funded sender to `bob` through `nodes`.
fn transfer(nodes: &[&Node]) {
    let key = sender();
    for nonce in 0..TRANSFERS {
        let mut tx = Transaction::new(key.address(), nonce, "bob", 1, 1);
        // Every transfer carries the key: a keyless one waits until the key is committed.
        tx.sign_with(&key, nodes[0].network_id(), true);
        for node in nodes {
            node.submit_transaction(tx.clone()).expect("admitted");
        }
    }
    wait("transfers committed", || {
        nodes[0].get_account("bob").map(|a| a.balance) == Some(TRANSFERS)
    });
}

/// Heights of committed blocks that carry transactions, and how many data items each has.
fn blocks_with_transactions(node: &Node, store: &MemKVStore) -> Vec<(u64, usize)> {
    (0..=node.highest_committed_height().unwrap())
        .filter_map(|height| {
            let hash = node.committed_block_at_height(height)?;
            // A snapshot, so a block being pruned is read whole or pruned, never half.
            let data = store.snapshot().block_data(&hash).ok()??;
            let payload = BlockPayload::from_bytes(data.vec().first()?.bytes()).ok()?;
            (!payload.transactions.is_empty()).then_some((height, data.vec().len()))
        })
        .collect()
}

/// Committed heights up to `last` whose parent certificate's signatures were pruned.
fn pruned_certificates(node: &Node, store: &MemKVStore, last: u64) -> Vec<u64> {
    (0..=last)
        .filter(|&height| {
            node.committed_block_at_height(height)
                .and_then(|hash| store.snapshot().block_justify(&hash).ok())
                .is_some_and(|justify| justify.signatures.is_pruned())
        })
        .collect()
}

#[test]
fn test_old_witnesses_are_dropped_and_bodies_kept() {
    let key = PqSigningKey::from_seed(&[71u8; 32]);
    let validators = [(key.public_key().clone(), 1)];
    let hub = ChannelNetworkHub::new();
    let (node, store) = start(&key, &validators, &hub, Some(RETENTION));
    wait("first commit", || node.highest_committed_height().is_some());
    transfer(&[&node]);

    let last_tx_height = blocks_with_transactions(&node, &store).last().unwrap().0;
    wait("witnesses dropped past the transfers", || {
        pruned_height(&store).is_some_and(|h| h >= last_tx_height)
    });
    let blocks = blocks_with_transactions(&node, &store);
    assert!(!blocks.is_empty());
    assert!(
        blocks.iter().all(|&(_, items)| items == 1),
        "witnesses kept: {blocks:?}"
    );
    // Bodies still name every transfer, and the chain keeps committing.
    let transfers: usize = (0..=last_tx_height)
        .filter_map(|h| node.committed_block_at_height(h))
        .filter_map(|hash| store.snapshot().block_data(&hash).ok()?)
        .filter_map(|data| BlockPayload::from_bytes(data.vec()[0].bytes()).ok())
        .map(|payload| payload.transactions.len())
        .sum();
    assert_eq!(transfers as u64, TRANSFERS);
    // Certificates of old blocks lost their signatures too, except the genesis PC (height 0)
    // and the checkpoint at height 1.
    let pruned = pruned_certificates(&node, &store, last_tx_height);
    assert!(!pruned.is_empty() && !pruned.contains(&0) && !pruned.contains(&1));
    let height = node.highest_committed_height().unwrap();
    wait("later commits", || {
        node.highest_committed_height().unwrap() > height + 2
    });
}

#[test]
fn test_without_retention_every_witness_is_kept() {
    let key = PqSigningKey::from_seed(&[72u8; 32]);
    let validators = [(key.public_key().clone(), 1)];
    let hub = ChannelNetworkHub::new();
    let (node, store) = start(&key, &validators, &hub, None);
    wait("first commit", || node.highest_committed_height().is_some());
    transfer(&[&node]);
    let height = node.highest_committed_height().unwrap();
    wait("later commits", || {
        node.highest_committed_height().unwrap() > height + 2
    });
    assert_eq!(pruned_height(&store), None);
    assert!(pruned_certificates(&node, &store, height).is_empty());
    let blocks = blocks_with_transactions(&node, &store);
    assert!(blocks.iter().all(|&(_, items)| items == 2), "{blocks:?}");
}

/// Five validators, one started only later with an empty store. The other four commit
/// transfers and drop their witnesses; the fifth then syncs those blocks as bodies alone and
/// reaches the same state.
#[test]
fn test_a_lagging_validator_syncs_pruned_blocks() {
    let keys: Vec<PqSigningKey> = (0..5u8)
        .map(|i| PqSigningKey::from_seed(&[80 + i; 32]))
        .collect();
    let validators: Vec<_> = keys.iter().map(|k| (k.public_key().clone(), 1)).collect();
    let hub = ChannelNetworkHub::new();
    let nodes: Vec<(Node, MemKVStore)> = keys[..4]
        .iter()
        .map(|key| start(key, &validators, &hub, Some(RETENTION)))
        .collect();
    let live: Vec<&Node> = nodes.iter().map(|(node, _)| node).collect();
    wait("first commit", || {
        live[0].highest_committed_height().is_some()
    });
    transfer(&live);

    let last_tx_height = blocks_with_transactions(live[0], &nodes[0].1)
        .last()
        .unwrap()
        .0;
    wait("every live validator pruned past the transfers", || {
        nodes
            .iter()
            .all(|(_, store)| pruned_height(store).is_some_and(|h| h >= last_tx_height))
    });
    let (late, late_store) = &start(&keys[4], &validators, &hub, None);
    wait("lagging validator caught up", || {
        late.get_account("bob").map(|a| a.balance) == Some(TRANSFERS)
    });
    let address = sender().address();
    assert_eq!(late.get_account(&address), live[0].get_account(&address));
    // It holds the synced blocks as bodies alone: they came from pruned peers.
    let synced = blocks_with_transactions(late, late_store);
    assert!(
        synced.iter().any(|&(_, items)| items == 1),
        "expected blocks synced without witness: {synced:?}"
    );
    // ... and with pruned certificates, accepted through the sync proofs.
    assert!(
        !pruned_certificates(late, late_store, last_tx_height).is_empty(),
        "expected blocks synced with pruned certificates"
    );
}
