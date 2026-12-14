use miraset_chain::core::types::{NetworkId, Transaction};
use miraset_chain::crypto::PqSigningKey;
use miraset_chain::mempool::Mempool;
use miraset_chain::network::{ChannelNetwork, ChannelNetworkHub};
use miraset_chain::node::{MirasetNode, NodeConfig, init_genesis_with_params};
use miraset_chain::storage::RedbKVStore;
use std::thread;
use std::time::{Duration, Instant};

mod common;
use common::pocc::{Pocc, wait_epoch_over};

fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn test_node_consensus_with_durable_redb() {
    let tmp = tempfile::NamedTempFile::new().unwrap();
    let db_path = tmp.path().to_path_buf();

    let signing_key = PqSigningKey::from_seed(&[10u8; 32]);
    let vk = signing_key.public_key().validator_id();
    let alice_key = PqSigningKey::from_seed(&[11u8; 32]);
    let alice_addr = alice_key.address();
    let hub = ChannelNetworkHub::new();
    let network = ChannelNetwork::new(vk, hub);
    let kv_store = RedbKVStore::open(&db_path).expect("failed to open redb store");

    let mut pocc = Pocc::new("worker_gpu_redb", 206);
    let validators = vec![(signing_key.public_key().clone(), 100)];
    let parties = pocc.genesis_accounts();
    let mut initial_accounts: Vec<(&str, u64)> =
        parties.iter().map(|(a, b)| (a.as_str(), *b)).collect();
    initial_accounts.extend([(alice_addr.as_str(), 20_000), ("bob", 500)]);
    init_genesis_with_params(
        kv_store.clone(),
        1337,
        &validators,
        &initial_accounts,
        &pocc.params(),
    );

    let mempool = Mempool::new();
    let config = NodeConfig::devnet(signing_key.clone());

    // 1. Start node with durable Redb store
    let node = MirasetNode::start(config, kv_store, network, mempool);
    pocc.network = node.network_id();

    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    wait_for("worker registration", || {
        node.get_worker("worker_gpu_redb").is_some()
    });

    // Alice locks the 250-token job (cost 500), then a signed transfer and the receipt.
    assert!(
        node.submit_transaction(pocc.reserve(&alice_key, 0, "redb_task_01", 500, 250))
            .is_ok()
    );
    wait_for("escrow", || node.get_escrow("redb_task_01").is_some());
    let mut tx = Transaction::new(&alice_addr, 1, "bob", 2_000, 100);
    tx.sign_with(&alice_key, node.network_id(), true);
    assert!(node.submit_transaction(tx).is_ok());
    assert!(
        node.submit_receipt(pocc.receipt("redb_task_01", &alice_addr, 250))
            .is_ok()
    );
    wait_for("transfer and receipt", || {
        node.has_task("redb_task_01") && node.get_account("bob").map(|a| a.balance) == Some(2_500)
    });
    wait_epoch_over(&node);
    assert!(node.submit_transaction(pocc.close_epoch(0, 0)).is_ok());
    wait_for("finalized", || node.is_task_settled("redb_task_01"));

    // Initial 20_000 - escrow fee(1) - transfer(2_000 + 100) - job cost(500) = 17_399
    assert_eq!(node.get_account(&alice_addr).unwrap().balance, 17_399);
    let worker = node
        .get_worker("worker_gpu_redb")
        .expect("worker not found");
    assert_eq!((worker.completed_tasks, worker.epoch_tokens), (1, 0));

    let highest_qc_block = node.highest_committed_block();
    assert!(highest_qc_block.is_some());

    // Clean drop of active node
    drop(node);

    // 2. Simulate Node restart: Re-open Redb from disk and verify committed state is intact
    let reloaded_kv = RedbKVStore::open(&db_path).expect("failed to reopen redb");
    let net2 = ChannelNetwork::new(vk, ChannelNetworkHub::new());
    let pool2 = Mempool::new();
    let config2 = NodeConfig::devnet(signing_key);

    let node2 = MirasetNode::start(config2, reloaded_kv, net2, pool2);

    // Verify persisted state survived the restart
    assert!(node2.is_task_settled("redb_task_01"));
    let reloaded_alice = node2
        .get_account(&alice_addr)
        .expect("reloaded alice not found");
    assert_eq!(reloaded_alice.balance, 17_399);

    let reloaded_worker = node2
        .get_worker("worker_gpu_redb")
        .expect("reloaded worker not found");
    assert_eq!(reloaded_worker.completed_tasks, 1);
    assert_eq!(reloaded_worker.epoch_tokens, 0);

    drop(node2);

    // 3. Verify fail-closed recovery when chain_id mismatches persisted genesis metadata
    let reloaded_kv_mismatch = RedbKVStore::open(&db_path).expect("failed to reopen redb");
    let net3 = ChannelNetwork::new(vk, ChannelNetworkHub::new());
    let pool3 = Mempool::new();
    let mut bad_config = NodeConfig::devnet(PqSigningKey::from_seed(&[10u8; 32]));
    bad_config.chain_id = 9999;
    assert!(MirasetNode::try_start(bad_config, reloaded_kv_mismatch, net3, pool3).is_err());

    // 4. Same chain id, another network (the genesis file names a different network id)
    let reloaded_kv_other = RedbKVStore::open(&db_path).expect("failed to reopen redb");
    let mut other_config = NodeConfig::devnet(PqSigningKey::from_seed(&[10u8; 32]));
    other_config.expected_network_id = Some(NetworkId::from_bytes([0xee; 32]));
    let err = MirasetNode::try_start(
        other_config,
        reloaded_kv_other,
        ChannelNetwork::new(vk, ChannelNetworkHub::new()),
        Mempool::new(),
    )
    .err()
    .expect("a store of another network is refused");
    assert!(err.contains("network_id mismatch"), "{err}");
}
