use miraset_chain::crypto::PqSigningKey;
use std::thread;
use std::time::{Duration, Instant};

use miraset_chain::core::types::Transaction;
use miraset_chain::mempool::Mempool;
use miraset_chain::network::ChannelNetwork;
use miraset_chain::network::ChannelNetworkHub;
use miraset_chain::node::{
    AdmissionError, MirasetNode, NodeConfig, init_genesis, init_genesis_with_params,
};

mod common;
use common::pocc::{COMPUTE_POOL, EPOCH_REWARD_BUDGET, Pocc, wait_epoch_over};
use miraset_chain::storage::MemKVStore;

/// The chain transactions are signed for: `NodeConfig`'s default chain id.
const TEST_CHAIN_ID: u64 = 1337;

/// Upper bound for a consensus-dependent condition; tests return as soon as it holds.
const CONSENSUS_TIMEOUT: Duration = Duration::from_secs(20);
const POLL_INTERVAL: Duration = Duration::from_millis(25);

/// Poll `condition` until it holds or `timeout` elapses. Returns whether it held.
fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if condition() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(POLL_INTERVAL);
    }
}

/// Single validator with the PoCC parties of `common::pocc` in genesis.
fn start_single(
    seed: u8,
    pocc: &mut Pocc,
    extra: &[(&str, u64)],
) -> MirasetNode<MemKVStore, ChannelNetwork> {
    let keypair = PqSigningKey::from_seed(&[seed; 32]);
    let vk = keypair.public_key().validator_id();
    let kv_store = MemKVStore::new();
    let parties = pocc.genesis_accounts();
    let mut accounts: Vec<(&str, u64)> = parties.iter().map(|(a, b)| (a.as_str(), *b)).collect();
    accounts.extend_from_slice(extra);
    init_genesis_with_params(
        kv_store.clone(),
        TEST_CHAIN_ID,
        &[(keypair.public_key().clone(), 100)],
        &accounts,
        &pocc.params(),
    );
    let network = ChannelNetwork::new(vk, ChannelNetworkHub::new());
    let node = MirasetNode::start(
        NodeConfig::devnet(keypair),
        kv_store,
        network,
        Mempool::new(),
    );
    pocc.network = node.network_id();
    node
}

fn register_worker(node: &MirasetNode<MemKVStore, ChannelNetwork>, pocc: &Pocc) {
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    assert!(
        wait_until(CONSENSUS_TIMEOUT, || node
            .get_worker(&pocc.worker_id)
            .is_some()),
        "worker registration not committed"
    );
}

#[test]
fn test_single_node_genesis_and_query() {
    let mut pocc = Pocc::default();
    let alice_key = PqSigningKey::from_seed(&[2u8; 32]);
    let alice_addr = alice_key.address();
    let node = start_single(1, &mut pocc, &[(alice_addr.as_str(), 10_000), ("bob", 500)]);

    // Genesis state is queryable.
    let alice = node
        .get_account(&alice_addr)
        .expect("Alice account should exist");
    assert_eq!((alice.balance, alice.nonce), (10_000, 0));
    assert_eq!(node.get_account("bob").unwrap().balance, 500);

    register_worker(&node, &pocc);
    let owner_before = node.get_account(&pocc.owner_address()).unwrap().balance;
    let mut commit_rx = node.subscribe_commits();

    // Alice locks escrow for 150 tokens (cost 300, nonce 0) and sends a transfer (nonce 1).
    assert!(
        node.submit_transaction(pocc.reserve(&alice_key, 0, "compute_task_001", 300, 150))
            .is_ok()
    );
    let mut tx = Transaction::new(&alice_addr, 1, "bob", 1000, 50);
    tx.sign_with(&alice_key, node.network_id(), true);
    assert!(node.submit_transaction(tx).is_ok());
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        node.get_escrow("compute_task_001").is_some()
    }));
    assert!(
        node.submit_receipt(pocc.receipt("compute_task_001", &alice_addr, 150))
            .is_ok()
    );

    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        node.has_task("compute_task_001")
            && node.get_account("bob").map(|a| a.balance) == Some(1_500)
    }));

    // Commit events carry the committed payload counts. Commit events read block data back from
    // the KV store, so this also guards the `block_data` compat override.
    let (mut committed_txs, mut committed_receipts) = (0, 0);
    wait_until(CONSENSUS_TIMEOUT, || {
        while let Ok(evt) = commit_rx.try_recv() {
            committed_txs += evt.tx_count;
            committed_receipts += evt.receipt_count;
        }
        committed_txs == 2 && committed_receipts == 1
    });
    assert_eq!((committed_txs, committed_receipts), (2, 1));
    assert_eq!(node.mempool().tx_count(), 0);

    // The lock is the payment: 10_000 - escrow fee(1) - transfer(1000 + 50) - prepay(300).
    assert!(!node.is_task_settled("compute_task_001"));
    assert_eq!(node.get_account(&alice_addr).unwrap().balance, 8_649);
    assert_eq!(
        node.get_account(&pocc.owner_address()).unwrap().balance,
        owner_before
    );

    wait_epoch_over(&node);
    assert!(node.submit_transaction(pocc.close_epoch(0, 0)).is_ok());
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        node.is_task_settled("compute_task_001")
    }));
    let worker = node.get_worker(&pocc.worker_id).expect("worker");
    assert_eq!(worker.completed_tasks, 1);
    assert_eq!(node.get_epoch(0).unwrap().total_tokens, 150);
    // Job cost plus the 60% compute pool. Capacity was not measured.
    assert_eq!(
        node.get_account(&pocc.owner_address()).unwrap().balance,
        owner_before + 300 + COMPUTE_POOL
    );
    assert_eq!(node.get_account("bob").unwrap().balance, 1_500);
}

#[test]
fn test_three_validator_cluster_consensus() {
    let mut pocc = Pocc::new("cluster_worker", 203);
    let hub = ChannelNetworkHub::new();
    let keypairs: Vec<PqSigningKey> = (1..=3)
        .map(|i| PqSigningKey::from_seed(&[i as u8; 32]))
        .collect();
    let validators: Vec<_> = keypairs
        .iter()
        .map(|kp| (kp.public_key().clone(), 100))
        .collect();

    let alice_key = PqSigningKey::from_seed(&[4u8; 32]);
    let alice_addr = alice_key.address();
    let parties = pocc.genesis_accounts();
    let mut accounts: Vec<(&str, u64)> = parties.iter().map(|(a, b)| (a.as_str(), *b)).collect();
    accounts.extend([(alice_addr.as_str(), 50_000), ("bob", 1_000)]);

    let nodes: Vec<_> = keypairs
        .into_iter()
        .map(|kp| {
            let kv = MemKVStore::new();
            init_genesis_with_params(
                kv.clone(),
                TEST_CHAIN_ID,
                &validators,
                &accounts,
                &pocc.params(),
            );
            let net = ChannelNetwork::new(kp.public_key().validator_id(), hub.clone());
            MirasetNode::start(NodeConfig::devnet(kp), kv, net, Mempool::new())
        })
        .collect();
    pocc.network = nodes[0].network_id();

    register_worker(&nodes[0], &pocc);
    assert!(
        nodes[0]
            .submit_transaction(pocc.reserve(&alice_key, 0, "task_cluster_01", 50, 25))
            .is_ok()
    );
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        nodes
            .iter()
            .all(|n| n.get_escrow("task_cluster_01").is_some())
    }));
    let mut tx = Transaction::new(&alice_addr, 1, "bob", 5_000, 100);
    tx.sign_with(&alice_key, nodes[0].network_id(), true);
    assert!(nodes[0].submit_transaction(tx).is_ok());
    assert!(
        nodes[0]
            .submit_receipt(pocc.receipt("task_cluster_01", &alice_addr, 25))
            .is_ok()
    );

    // 50_000 - escrow fee(1) - transfer(5_000 + 100) - prepay(50) = 44_849
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        nodes.iter().all(|n| {
            n.has_task("task_cluster_01")
                && n.get_account(&alice_addr).map(|a| a.balance) == Some(44_849)
        })
    }));
    wait_epoch_over(&nodes[0]);
    assert!(nodes[0].submit_transaction(pocc.close_epoch(0, 0)).is_ok());
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        nodes.iter().all(|n| n.is_task_settled("task_cluster_01"))
    }));
    for node in &nodes {
        assert!(node.is_task_settled("task_cluster_01"));
        assert_eq!(node.get_account(&alice_addr).unwrap().balance, 44_849);
        assert_eq!(
            node.get_worker("cluster_worker").unwrap().completed_tasks,
            1
        );
    }
}

#[test]
fn test_worker_bond_registration_unbonding_and_slashing() {
    let mut pocc = Pocc::new("gpu_worker_pro", 204);
    let owner = pocc.owner_address();
    let node = start_single(8, &mut pocc, &[]);
    // Amounts are scaled to base units (1 MIR = s base units); the bond is protocol-scale.
    let s = miraset_chain::core::types::MIR;

    // 1. Register with a 500 MIR bond.
    let bond_action = miraset_chain::core::types::WorkerBondAction::Register {
        worker_id: "gpu_worker_pro".to_string(),
        bond_amount: 500 * s,
        vram_gib: 80,
        endpoint: "10.0.0.5:9090".to_string(),
    };
    let mut bond_tx = Transaction::new_worker_bond(&owner, 0, 10, bond_action).unwrap();
    bond_tx.sign_with(&pocc.worker_owner, pocc.network, true);
    assert!(node.submit_transaction(bond_tx).is_ok());
    wait_until(CONSENSUS_TIMEOUT, || {
        node.get_worker("gpu_worker_pro").is_some()
    });
    let worker = node.get_worker("gpu_worker_pro").expect("registered");
    assert_eq!(
        (worker.stake, worker.active, worker.vram_gib),
        (500 * s, true, 80)
    );
    assert_eq!(worker.owner_address, owner);
    assert_eq!(worker.endpoint, "10.0.0.5:9090");
    // Genesis is 100 bonds + 10_000 = 10_000*s + 10_000; after bond(500*s) and fee(10).
    assert_eq!(node.get_account(&owner).unwrap().balance, 9_500 * s + 9_990);

    // 2. Unbond 470 MIR, leaving 30 MIR staked so the 10% penalty reaches into unbonding.
    let unbond_action = miraset_chain::core::types::WorkerBondAction::Unbond {
        worker_id: "gpu_worker_pro".to_string(),
        amount: 470 * s,
    };
    let mut unbond_tx = Transaction::new_worker_bond(&owner, 1, 10, unbond_action).unwrap();
    unbond_tx.sign_with(&pocc.worker_owner, pocc.network, true);
    assert!(node.submit_transaction(unbond_tx).is_ok());
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        node.get_worker("gpu_worker_pro").map(|w| w.stake) == Some(30 * s)
    }));
    // Two-step unbond: 470 MIR is unbonding (still slashable) and not yet paid; only the fee left.
    assert_eq!(
        node.get_worker("gpu_worker_pro").unwrap().unbonding,
        470 * s
    );
    assert_eq!(node.get_account(&owner).unwrap().balance, 9_500 * s + 9_980);

    let slash = |slash_amount| miraset_chain::core::types::WorkerBondAction::Slash {
        worker_id: "gpu_worker_pro".to_string(),
        slash_amount,
        reason: "task_timeout_delivery_failure".to_string(),
    };

    // 3. A slash by anyone but governance does not apply (TODO 8.5.1: anyone could burn bonds).
    let mut rogue = Transaction::new_worker_bond(&owner, 2, 5, slash(400 * s)).unwrap();
    rogue.sign_with(&pocc.worker_owner, pocc.network, true);
    assert!(matches!(
        node.submit_transaction(rogue.clone()),
        Err(AdmissionError::Invalid(_))
    ));
    // Execution refuses it too (a proposer need not run admission).
    assert!(node.mempool().insert_tx(rogue).is_ok());
    let height = node.highest_committed_height().unwrap();
    wait_until(CONSENSUS_TIMEOUT, || {
        node.highest_committed_height().unwrap() >= height + 5
    });
    assert_eq!(node.get_worker("gpu_worker_pro").unwrap().stake, 30 * s);

    // 4. A caller-supplied amount that is not the 10% base is rejected.
    let mut wrong =
        Transaction::new_worker_bond(pocc.governance_address(), 0, 5, slash(40 * s)).unwrap();
    wrong.sign_with(&pocc.governance, pocc.network, true);
    assert!(node.submit_transaction(wrong).is_ok());
    let height = node.highest_committed_height().unwrap();
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        node.highest_committed_height().unwrap() >= height + 3 && node.mempool().tx_count() == 0
    }));
    assert_eq!(node.get_worker("gpu_worker_pro").unwrap().stake, 30 * s);

    // 5. Zero means the normative penalty: 10% of stake + unbonding = 50 MIR, of which 20 MIR
    // comes out of the bond that is still unbonding.
    let mut slash_tx =
        Transaction::new_worker_bond(pocc.governance_address(), 0, 5, slash(0)).unwrap();
    slash_tx.sign_with(&pocc.governance, pocc.network, true);
    assert!(node.submit_transaction(slash_tx).is_ok());
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        node.get_worker("gpu_worker_pro").map(|w| w.unbonding) == Some(450 * s)
    }));
    let worker = node.get_worker("gpu_worker_pro").unwrap();
    assert_eq!(
        (worker.stake, worker.unbonding, worker.active),
        (0, 450 * s, false)
    );
    // The slash is on record; the refused rogue and wrong-amount slashes are not.
    let slashes = node.get_worker_slashes("gpu_worker_pro").unwrap().unwrap();
    assert_eq!(slashes.len(), 1);
    assert_eq!(
        (
            slashes[0].amount,
            slashes[0].stake_after,
            slashes[0].unbonding_after,
            slashes[0].epoch_id
        ),
        (50 * s, 0, 450 * s, worker.penalized_epoch)
    );
    assert!(slashes[0].block_time_ms > 0);
    assert_eq!(
        slashes[0].cause,
        miraset_chain::core::types::SlashCause::Governance {
            reason: "task_timeout_delivery_failure".to_string()
        }
    );
    assert_eq!(node.get_worker_slashes("no_such_worker").unwrap(), None);

    // 6. A larger caller amount is still not a slash.
    let mut big =
        Transaction::new_worker_bond(pocc.governance_address(), 1, 5, slash(380 * s)).unwrap();
    big.sign_with(&pocc.governance, pocc.network, true);
    assert!(node.submit_transaction(big).is_ok());
    let height = node.highest_committed_height().unwrap();
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        node.highest_committed_height().unwrap() >= height + 3
            && node.get_worker("gpu_worker_pro").unwrap().unbonding == 450 * s
            && node.mempool().tx_count() == 0
    }));

    // 7. Closing the epoch pays the remaining 450 MIR to the owner.
    wait_epoch_over(&node);
    let before = node.get_account(&owner).unwrap().balance;
    assert!(node.submit_transaction(pocc.close_epoch(1, 0)).is_ok());
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        node.get_current_epoch().map(|e| e.epoch_id) == Some(1)
    }));
    assert_eq!(node.get_worker("gpu_worker_pro").unwrap().unbonding, 0);
    assert_eq!(node.get_account(&owner).unwrap().balance, before + 450 * s);
}

#[test]
fn test_epoch_token_accumulation_and_system_rollover() {
    let mut pocc = Pocc::new("epoch_worker_1", 205);
    let client_key = PqSigningKey::from_seed(&[12u8; 32]);
    let client = client_key.address();
    let node = start_single(10, &mut pocc, &[(client.as_str(), 5_000)]);
    register_worker(&node, &pocc);
    assert!(
        node.submit_transaction(pocc.reserve(&client_key, 0, "task_epoch_001", 2_000, 1000))
            .is_ok()
    );
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        node.get_escrow("task_epoch_001").is_some()
    }));

    // 1. A receipt for 1000 tokens is anchored now and counted at finalization.
    assert!(
        node.submit_receipt(pocc.receipt("task_epoch_001", &client, 1000))
            .is_ok()
    );
    assert!(wait_until(CONSENSUS_TIMEOUT, || {
        node.get_current_epoch().map(|e| e.total_receipts) == Some(1)
    }));
    assert_eq!(node.get_worker("epoch_worker_1").unwrap().epoch_tokens, 0);
    let epoch = node.get_current_epoch().unwrap();
    assert_eq!(
        (epoch.epoch_id, epoch.total_tokens, epoch.reward_budget),
        (0, 0, EPOCH_REWARD_BUDGET)
    );

    // 2. Anyone but governance cannot close the epoch (closing mints the budget).
    let mut rogue = Transaction::new(pocc.owner_address(), 1, "system:epoch_manager", 0, 10);
    rogue.payload = 0u64.to_be_bytes().to_vec();
    rogue.sign_with(&pocc.worker_owner, pocc.network, true);
    assert!(matches!(
        node.submit_transaction(rogue.clone()),
        Err(AdmissionError::Invalid(_))
    ));
    assert!(node.mempool().insert_tx(rogue).is_ok());
    let height = node.highest_committed_height().unwrap();
    wait_until(CONSENSUS_TIMEOUT, || {
        node.highest_committed_height().unwrap() >= height + 5
    });
    assert_eq!(node.get_current_epoch().unwrap().epoch_id, 0);

    // 3. Governance closes epoch 0 once it has lasted EPOCH_SECONDS of block time.
    wait_epoch_over(&node);
    let owner_before = node.get_account(&pocc.owner_address()).unwrap().balance;
    assert!(node.submit_transaction(pocc.close_epoch(0, 0)).is_ok());
    wait_until(CONSENSUS_TIMEOUT, || {
        node.get_current_epoch().map(|e| e.epoch_id) == Some(1)
    });

    // 60% of the budget is the compute pool; the only worker earned all of it. Capacity is not
    // measured, so the 40% capacity pool rolls over into epoch 1. The job cost is paid here too.
    let compute_pool = COMPUTE_POOL;
    let finalized = node.get_epoch(0).expect("finalized epoch 0");
    assert_eq!(finalized.total_tokens, 1000);
    assert_eq!(
        finalized.status,
        miraset_chain::core::types::EpochStatus::Finalized
    );
    let distribution = finalized.distribution.expect("distribution");
    assert_eq!(
        distribution.worker_rewards.get("epoch_worker_1"),
        Some(&compute_pool)
    );
    assert_eq!(
        distribution.undistributed,
        EPOCH_REWARD_BUDGET - compute_pool
    );
    assert_eq!(
        node.get_account(&pocc.owner_address()).unwrap().balance,
        owner_before + 2_000 + compute_pool
    );

    let next = node.get_current_epoch().unwrap();
    assert_eq!((next.epoch_id, next.total_tokens), (1, 0));
    assert_eq!(next.status, miraset_chain::core::types::EpochStatus::Active);
    assert_eq!(
        next.reward_budget,
        EPOCH_REWARD_BUDGET + (EPOCH_REWARD_BUDGET - compute_pool)
    );
    let worker = node.get_worker("epoch_worker_1").unwrap();
    assert_eq!(
        (worker.epoch_tokens, worker.rewards_accumulated),
        (0, compute_pool)
    );
}

#[test]
fn test_four_validator_fault_bound_and_partition_healing() {
    // n = 4 validators: 3 honest validators (power 3 each = 9) and 1 faulty/isolated
    // validator (power 1, < 1/3 of total 10 stake; quorum >= 7).
    // With InterleavedWrr, threshold=2 (views 4..7) and threshold=3 (views 7..10)
    // guarantee 6 consecutive honest leader slots regardless of VerifyingKey sort order.
    let hub = ChannelNetworkHub::new();

    let keypairs: Vec<PqSigningKey> = (21..=24)
        .map(|i| PqSigningKey::from_seed(&[i as u8; 32]))
        .collect();
    let vks: Vec<_> = keypairs
        .iter()
        .map(|kp| kp.public_key().validator_id())
        .collect();
    let validators: Vec<_> = keypairs
        .iter()
        .zip([3, 3, 3, 1])
        .map(|(kp, power)| (kp.public_key().clone(), power))
        .collect();

    let alice_key = PqSigningKey::from_seed(&[25u8; 32]);
    let alice_addr = alice_key.address();
    let initial_accounts = vec![(alice_addr.as_str(), 100_000), ("bob", 1_000)];

    // Isolate validator 3 (faulty/unreachable, within < 1/3 stake bound)
    hub.isolate_peer(vks[3]);

    let mut nodes = Vec::new();
    for kp in keypairs {
        let vk = kp.public_key().validator_id();
        let kv = MemKVStore::new();
        init_genesis(kv.clone(), &validators, &initial_accounts);
        let net = ChannelNetwork::new(vk, hub.clone());
        let pool = Mempool::new();
        // Sub-second view time: regression for the vendored pacemaker patch (upstream truncated
        // 350ms to 0s, so no view ever completed and nothing committed).
        let config = NodeConfig {
            max_view_time: Duration::from_millis(350),
            ..NodeConfig::devnet(kp)
        };
        nodes.push(MirasetNode::start(config, kv, net, pool));
    }

    // Gossip transaction to the honest validators' mempools while validator 3 is isolated
    let mut tx = Transaction::new(&alice_addr, 0, "bob", 2_000, 50);
    tx.sign_with(&alice_key, nodes[0].network_id(), true);
    for honest_node in &nodes[..3] {
        assert!(honest_node.submit_transaction(tx.clone()).is_ok());
    }

    // Wait for honest 3-of-4 quorum to advance views around the isolated validator and commit
    wait_until(CONSENSUS_TIMEOUT, || {
        nodes[..3]
            .iter()
            .all(|n| n.get_account("bob").map(|a| a.balance) == Some(3_000))
    });

    // Verify all 3 honest validators finalized the transaction identically with no conflicting finality
    for honest_node in &nodes[..3] {
        let bob = honest_node.get_account("bob").expect("bob should exist");
        assert_eq!(bob.balance, 3_000);
        let alice = honest_node
            .get_account(&alice_addr)
            .expect("alice should exist");
        assert_eq!(alice.balance, 97_950);
        assert!(honest_node.highest_committed_block().is_some());
    }

    // Heal the partition so validator 3 rejoins and catches up via BlockSync/consensus
    hub.clear_faults();
    let mut tx2 = Transaction::new(&alice_addr, 1, "bob", 1_000, 50);
    tx2.sign_with(&alice_key, nodes[0].network_id(), true);
    for honest_node in &nodes[..3] {
        assert!(honest_node.submit_transaction(tx2.clone()).is_ok());
    }

    wait_until(CONSENSUS_TIMEOUT, || {
        nodes
            .iter()
            .all(|n| n.get_account("bob").map(|a| a.balance) == Some(4_000))
    });

    // Verify all 4 validators (including the healed lagging validator) converge on the finalized state
    for node in &nodes {
        let bob = node
            .get_account("bob")
            .expect("bob should exist on all nodes");
        assert_eq!(bob.balance, 4_000);
        let alice = node
            .get_account(&alice_addr)
            .expect("alice should exist on all nodes");
        assert_eq!(alice.balance, 96_900);
        assert_eq!(alice.nonce, 2);
    }

    drop(nodes);
}
