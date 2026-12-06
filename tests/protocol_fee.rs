//! Protocol minimum fee per byte (owner decision 2026-12-05, option B): a transaction pays at
//! least `fee_base + fee_per_byte × encoded size`. Admission refuses less, and execution, which
//! block production and validation share, never applies it.

use miraset_chain::core::types::{ProtocolParams, Transaction};
use miraset_chain::crypto::PqSigningKey;
use miraset_chain::mempool::Mempool;
use miraset_chain::network::{ChannelNetwork, ChannelNetworkHub};
use miraset_chain::node::{AdmissionError, MirasetNode, NodeConfig, init_genesis_with_params};
use miraset_chain::storage::MemKVStore;
use std::thread;
use std::time::{Duration, Instant};

const FEE_BASE: u64 = 10;
const FEE_PER_BYTE: u64 = 2;
const FUNDS: u64 = 1_000_000;
const COMMIT_TIMEOUT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(20);

type Node = MirasetNode<MemKVStore, ChannelNetwork>;

fn account(seed: u8) -> PqSigningKey {
    PqSigningKey::from_seed(&[seed; 32])
}

fn start(funded: &[&PqSigningKey]) -> Node {
    let validator = PqSigningKey::from_seed(&[90u8; 32]);
    let vk = validator.public_key().validator_id();
    let kv = MemKVStore::new();
    let addresses: Vec<String> = funded.iter().map(|k| k.address()).collect();
    let accounts: Vec<(&str, u64)> = addresses.iter().map(|a| (a.as_str(), FUNDS)).collect();
    let params = ProtocolParams {
        fee_base: FEE_BASE,
        fee_per_byte: FEE_PER_BYTE,
        ..ProtocolParams::default()
    };
    init_genesis_with_params(
        kv.clone(),
        1337,
        &[(validator.public_key().clone(), 1)],
        &accounts,
        &params,
    );
    let config = NodeConfig {
        max_view_time: Duration::from_millis(500),
        ..NodeConfig::devnet(validator)
    };
    let node = MirasetNode::start(
        config,
        kv,
        ChannelNetwork::new(vk, ChannelNetworkHub::new()),
        Mempool::new(),
    );
    wait("first commit", || node.highest_committed_height().is_some());
    node
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < COMMIT_TIMEOUT, "timed out: {what}");
        thread::sleep(POLL);
    }
}

/// A transfer whose fee is the protocol minimum for its size plus `extra` (may be negative).
fn transfer(node: &Node, key: &PqSigningKey, to: &str, extra: i64) -> Transaction {
    let params = node.protocol_params();
    let mut tx = Transaction::new(key.address(), 0, to, 7, 0);
    tx.sign_with(key, node.network_id(), true);
    // The fee is a fixed-width field, so the size does not depend on its value.
    let min = params.min_fee(tx.encoded_len().unwrap()).unwrap();
    tx.fee = min.checked_add_signed(extra).unwrap();
    tx.sign_with(key, node.network_id(), true);
    tx
}

#[test]
fn test_admission_refuses_a_fee_below_the_protocol_minimum_for_the_size() {
    let alice = account(91);
    let node = start(&[&alice]);

    let short = transfer(&node, &alice, "bob", -1);
    assert_eq!(
        node.submit_transaction(short),
        Err(AdmissionError::Invalid(
            "fee below the protocol minimum for its size"
        ))
    );

    let exact = transfer(&node, &alice, "bob", 0);
    let fee = exact.fee;
    assert_eq!(
        fee,
        FEE_BASE + FEE_PER_BYTE * exact.encoded_len().unwrap() as u64
    );
    node.submit_transaction(exact).expect("admitted");
    wait("transfer committed", || {
        node.get_account("bob").map(|a| a.balance) == Some(7)
    });
    let sender = node.get_account(&alice.address()).unwrap();
    assert_eq!(sender.balance, FUNDS - 7 - fee);
}

#[test]
fn test_execution_never_applies_an_underpaying_transaction() {
    let alice = account(92);
    let carol = account(93);
    let node = start(&[&alice, &carol]);

    // Straight into the pool, past admission: only execution can keep it out of a block.
    let short = transfer(&node, &alice, "bob", -1);
    node.mempool().insert_tx(short).expect("pooled");
    let paying = transfer(&node, &carol, "dave", 0);
    node.mempool().insert_tx(paying).expect("pooled");

    wait("paying transfer committed", || {
        node.get_account("dave").map(|a| a.balance) == Some(7)
    });
    // Blocks after the paying one have had every chance to include the underpaying one.
    let height = node.highest_committed_height().unwrap();
    wait("three more blocks", || {
        node.highest_committed_height().unwrap() >= height + 3
    });
    assert_eq!(node.get_account("bob").map(|a| a.balance), None);
    assert_eq!(node.get_account(&alice.address()).unwrap().nonce, 0);
}
