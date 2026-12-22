//! End-to-end key rotation (vault ADR-0021).
//!
//! A funded account rotates to a new key; the old key can no longer authorize transactions,
//! the new key can, and pending old-key transactions are dropped from the mempool.

use miraset_chain::core::types::{NetworkId, Transaction};
use miraset_chain::crypto::PqSigningKey;
use miraset_chain::mempool::Mempool;
use miraset_chain::network::{ChannelNetwork, ChannelNetworkHub};
use miraset_chain::node::{
    MirasetNode, NodeConfig, UNSALTED_GENESIS, init_genesis_with_params, network_id_for,
};
use miraset_chain::storage::MemKVStore;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod common;
use common::paused_network::PausableNetwork;

const TEST_CHAIN_ID: u64 = 1337;

fn validator() -> PqSigningKey {
    PqSigningKey::from_seed(&[7u8; 32])
}

fn address(key: &PqSigningKey) -> String {
    key.address()
}

type TestNode = Arc<MirasetNode<MemKVStore, PausableNetwork>>;

fn setup_node(owner: &PqSigningKey) -> (TestNode, NetworkId, PausableNetwork) {
    let keypair = validator();
    let vk = keypair.public_key().validator_id();
    let hub = ChannelNetworkHub::new();
    let network = PausableNetwork::new(ChannelNetwork::new(vk, hub));
    let kv_store = MemKVStore::new();

    let owner_address = address(owner);
    let initial_accounts: Vec<(&str, u64)> = vec![(owner_address.as_str(), 5_000)];
    let params = miraset_chain::core::types::ProtocolParams::default();
    let network_id = network_id_for(
        TEST_CHAIN_ID,
        &UNSALTED_GENESIS,
        &[(keypair.public_key().clone(), 100)],
        &initial_accounts,
        &params,
    );

    init_genesis_with_params(
        kv_store.clone(),
        TEST_CHAIN_ID,
        &[(keypair.public_key().clone(), 100)],
        &initial_accounts,
        &params,
    );

    let mempool = Mempool::new();
    let config = NodeConfig::devnet(keypair);
    let node = Arc::new(MirasetNode::start(
        config,
        kv_store,
        network.clone(),
        mempool,
    ));
    assert_eq!(node.network_id(), network_id);

    (node, network_id, network)
}

fn signed_transfer(
    sender: &PqSigningKey,
    recipient: &str,
    nonce: u64,
    network: NetworkId,
    include_pubkey: bool,
) -> Transaction {
    let mut tx = Transaction::new(address(sender), nonce, recipient, 1, 1);
    tx.sign_with(sender, network, include_pubkey);
    tx
}

/// Sign a transfer from `sender_address` with `signer`, without changing the sender.
/// Needed after a rotation, when the signing key no longer hashes to the sender address.
fn signed_transfer_as(
    sender_address: &str,
    signer: &PqSigningKey,
    recipient: &str,
    nonce: u64,
    network: NetworkId,
) -> Transaction {
    let mut tx = Transaction::new(sender_address, nonce, recipient, 1, 1);
    tx.signature = signer.sign(&tx.canonical_sign_bytes(network)).to_hex();
    tx
}

fn wait_for<F: Fn() -> bool>(description: &str, deadline: Instant, condition: F) {
    while !condition() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {description}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn test_key_rotation_changes_the_authorizing_key() {
    let owner = PqSigningKey::from_seed(&[21u8; 32]);
    let new_key = PqSigningKey::from_seed(&[22u8; 32]);
    let (node, network, _) = setup_node(&owner);
    let recipient = address(&PqSigningKey::from_seed(&[23u8; 32]));

    // First, a normal transfer from the original key registers it.
    let first = signed_transfer(&owner, &recipient, 0, network, true);
    assert!(node.submit_transaction(first).is_ok());

    wait_for(
        "first transfer to commit",
        Instant::now() + Duration::from_secs(20),
        || {
            node.get_account(&address(&owner))
                .is_some_and(|a| a.nonce == 1)
        },
    );
    assert_eq!(
        node.registered_key(&address(&owner)),
        Some(owner.public_key().clone())
    );

    // Rotate to the new key.
    let mut rotate = Transaction::new_rotate_key(address(&owner), 1, 1, &new_key, network);
    rotate.sign_with(&owner, network, false);
    assert!(
        node.submit_transaction(rotate).is_ok(),
        "rotation should be admitted"
    );

    wait_for(
        "rotation to commit",
        Instant::now() + Duration::from_secs(20),
        || {
            node.get_account(&address(&owner))
                .is_some_and(|a| a.nonce == 2)
                && node.registered_key(&address(&owner)).as_ref() == Some(new_key.public_key())
        },
    );

    // A transaction signed with the old key is now rejected at admission.
    let old_key_tx = signed_transfer(&owner, &recipient, 2, network, false);
    assert!(
        node.submit_transaction(old_key_tx).is_err(),
        "old key must no longer authorize the address"
    );

    // The same transfer signed with the new key is accepted.
    let new_key_tx = signed_transfer_as(&address(&owner), &new_key, &recipient, 2, network);
    assert!(
        node.submit_transaction(new_key_tx.clone()).is_ok(),
        "new key should authorize the address"
    );

    wait_for(
        "new-key transfer to commit",
        Instant::now() + Duration::from_secs(20),
        || {
            node.get_account(&address(&owner))
                .is_some_and(|a| a.nonce == 3)
        },
    );
}

#[test]
fn test_mempool_drops_old_key_transactions_after_rotation_commits() {
    let owner = PqSigningKey::from_seed(&[31u8; 32]);
    let new_key = PqSigningKey::from_seed(&[32u8; 32]);
    let (node, network, link) = setup_node(&owner);
    let recipient = address(&PqSigningKey::from_seed(&[33u8; 32]));

    // Register the original key.
    let first = signed_transfer(&owner, &recipient, 0, network, true);
    assert!(node.submit_transaction(first).is_ok());
    wait_for(
        "first transfer to commit",
        Instant::now() + Duration::from_secs(20),
        || {
            node.get_account(&address(&owner))
                .is_some_and(|a| a.nonce == 1)
        },
    );

    // Submit the rotation first, then queue two transactions signed with the current (old) key.
    // The chain stands still meanwhile: once the rotation is in a block, the old key's
    // transactions are evicted and new ones refused, however short the time between two calls.
    link.pause_until_idle();
    let mut rotate = Transaction::new_rotate_key(address(&owner), 1, 1, &new_key, network);
    rotate.sign_with(&owner, network, false);
    assert!(node.submit_transaction(rotate).is_ok());

    let old_tx_1 = signed_transfer(&owner, &recipient, 2, network, false);
    let old_tx_2 = signed_transfer(&owner, &recipient, 3, network, false);

    assert!(node.submit_transaction(old_tx_1).is_ok());
    assert!(node.submit_transaction(old_tx_2).is_ok());
    assert_eq!(node.mempool().tx_count(), 3);
    link.resume();

    wait_for(
        "rotation to commit and drop old-key mempool entries",
        Instant::now() + Duration::from_secs(20),
        || {
            node.get_account(&address(&owner))
                .is_some_and(|a| a.nonce == 2)
                && node.mempool().tx_count() == 0
        },
    );

    assert_eq!(node.mempool().tx_count(), 0);
}
