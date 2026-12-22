//! TODO 8.5.1: receipt settlement rules enforced by block execution, not only by RPC admission.
//! Adversarial receipts go straight into the mempool (bypassing admission, as a malicious or
//! buggy proposer would), next to one valid receipt. A receipt only anchors a prepaid escrow.
//! Payment moves at epoch finalization, after the challenge window: `tokens × price` to the
//! worker's owner and any unused prepay back to the client.

use miraset_chain::app::MirasetApp;
use miraset_chain::crypto::PqSigningKey;
use miraset_chain::mempool::Mempool;
use miraset_chain::network::{ChannelNetwork, ChannelNetworkHub};
use miraset_chain::node::{MirasetNode, NodeConfig, init_genesis_with_params};
use miraset_chain::storage::MemKVStore;
use std::thread;
use std::time::{Duration, Instant};

mod common;
use common::pocc::{
    CHAIN_ID, COMPUTE_POOL, FEE, PRICE_PER_TOKEN, Pocc, address, key, wait_epoch_over,
};

const TIMEOUT: Duration = Duration::from_secs(20);
const CLIENT_BALANCE: u64 = 10_000;
const TOKENS: u64 = 40;

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + TIMEOUT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        thread::sleep(Duration::from_millis(20));
    }
}

fn start(pocc: &mut Pocc, client: &str) -> MirasetNode<MemKVStore, ChannelNetwork> {
    start_with(pocc, client, &[])
}

fn start_with(
    pocc: &mut Pocc,
    client: &str,
    extra: &[(&str, u64)],
) -> MirasetNode<MemKVStore, ChannelNetwork> {
    let params = pocc.params();
    start_params(pocc, client, extra, &params)
}

/// Start the node and point `pocc` at its network.
fn start_params(
    pocc: &mut Pocc,
    client: &str,
    extra: &[(&str, u64)],
    params: &miraset_chain::core::types::ProtocolParams,
) -> MirasetNode<MemKVStore, ChannelNetwork> {
    let validator = PqSigningKey::from_seed(&[150; 32]);
    let vk = validator.public_key().validator_id();
    let kv = MemKVStore::new();
    let parties = pocc.genesis_accounts();
    let mut accounts: Vec<(&str, u64)> = parties.iter().map(|(a, b)| (a.as_str(), *b)).collect();
    accounts.push((client, CLIENT_BALANCE));
    accounts.extend_from_slice(extra);
    init_genesis_with_params(
        kv.clone(),
        CHAIN_ID,
        &[(validator.public_key().clone(), 1)],
        &accounts,
        params,
    );
    let network = ChannelNetwork::new(vk, ChannelNetworkHub::new());
    let node = MirasetNode::start(NodeConfig::devnet(validator), kv, network, Mempool::new());
    pocc.network = node.network_id();
    node
}

/// The client allows the fixture coordinator to charge it `amount` (its nonce 0).
fn allow(
    node: &MirasetNode<MemKVStore, ChannelNetwork>,
    pocc: &Pocc,
    client: &PqSigningKey,
    amount: u64,
) {
    assert!(
        node.submit_transaction(pocc.allow(client, 0, amount))
            .is_ok()
    );
    let coordinator = address(&pocc.coordinator);
    wait("allowance", || {
        node.allowance(&address(client), &coordinator) == amount
    });
}

fn close_epoch_0(node: &MirasetNode<MemKVStore, ChannelNetwork>, pocc: &Pocc, nonce: u64) {
    wait_epoch_over(node);
    assert!(node.submit_transaction(pocc.close_epoch(nonce, 0)).is_ok());
    wait("epoch 1", || {
        node.get_current_epoch().map(|e| e.epoch_id) == Some(1)
    });
}

#[test]
fn test_only_authorized_paid_worker_signed_receipts_settle() {
    let mut pocc = Pocc::default();
    let client_key = key(151);
    let client = address(&client_key);
    let node = start(&mut pocc, &client);
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    wait("worker registered", || {
        node.get_worker(&pocc.worker_id).is_some()
    });
    let cost = TOKENS * PRICE_PER_TOKEN;
    let extra = 25;
    assert!(
        node.submit_transaction(pocc.reserve(&client_key, 0, "valid", cost + extra, TOKENS))
            .is_ok()
    );
    wait("escrow", || node.get_escrow("valid").is_some());
    assert_eq!(
        node.get_account(&client).unwrap().balance,
        CLIENT_BALANCE - FEE - cost - extra
    );
    let owner_before = node.get_account(&pocc.owner_address()).unwrap().balance;

    let mempool = node.mempool();
    let insert = |receipt| assert!(mempool.insert_receipt(receipt).is_ok());

    // Co-signed by a key that is not a genesis coordinator.
    let mut forged = pocc.receipt("forged-coordinator", &client, TOKENS);
    forged.sign_with(&key(160), pocc.network);
    insert(forged);
    // Not signed by the worker, or signed by someone else's key.
    let mut unsigned = pocc.receipt("no-worker-signature", &client, TOKENS);
    unsigned.worker_signature.clear();
    insert(unsigned);
    let mut impostor = pocc.receipt("impostor-worker", &client, TOKENS);
    impostor.sign_as_worker(&key(161), pocc.network);
    insert(impostor);
    // A worker that never registered (before this, settlement created it with a default
    // record and counted its tokens).
    let ghost = Pocc {
        network: pocc.network,
        ..Pocc::new("ghost-worker", 162)
    };
    insert(ghost.receipt("unregistered-worker", &client, TOKENS));
    // Cost that does not match tokens × price (overpaying the worker, underpaying).
    let mut inflated = pocc.receipt("inflated-reward", &client, TOKENS);
    inflated.worker_reward += 1;
    pocc.sign(&mut inflated);
    insert(inflated);
    let mut cheap = pocc.receipt("cheap-client", &client, TOKENS);
    cheap.client_cost -= 1;
    pocc.sign(&mut cheap);
    insert(cheap);
    // No client, unconfirmed delivery, and the worker paying itself.
    let mut no_client = pocc.receipt("no-client", "", TOKENS);
    no_client.client_address.clear();
    pocc.sign(&mut no_client);
    insert(no_client);
    let mut unconfirmed = pocc.receipt("unconfirmed", &client, TOKENS);
    unconfirmed.client_confirmed = false;
    pocc.sign(&mut unconfirmed);
    insert(unconfirmed);
    insert(pocc.receipt("wash-trade", &pocc.owner_address(), TOKENS));
    // More tokens than the escrow covers. No second lock, so it cannot reserve.
    insert(pocc.receipt("over-allowance", &client, 3 * TOKENS));
    // Signed over a proof hash that is not the receipt anchor.
    let mut unsealed = pocc.receipt("unsealed-anchor", &client, TOKENS);
    unsealed.proof_hash = "not-the-anchor".into();
    unsealed.sign_with(&pocc.coordinator, pocc.network);
    unsealed.sign_as_worker(&pocc.worker_owner, pocc.network);
    insert(unsealed);
    // The valid one.
    insert(pocc.receipt("valid", &client, TOKENS));

    wait("valid receipt anchored", || node.has_task("valid"));
    assert!(
        !node.is_task_settled("valid"),
        "payment waits for finalization"
    );
    assert_eq!(
        node.get_account(&pocc.owner_address()).unwrap().balance,
        owner_before
    );
    // A few more blocks give every other candidate its chance (and eviction).
    let height = node.highest_committed_height().unwrap();
    wait("more blocks", || {
        node.highest_committed_height().unwrap() >= height + 5
    });

    for task in [
        "forged-coordinator",
        "no-worker-signature",
        "impostor-worker",
        "unregistered-worker",
        "inflated-reward",
        "cheap-client",
        "no-client",
        "unconfirmed",
        "wash-trade",
        "over-allowance",
        "unsealed-anchor",
    ] {
        assert!(!node.has_task(task), "{task} anchored");
    }
    assert!(
        node.get_worker("ghost-worker").is_none(),
        "no worker is created by a receipt"
    );

    close_epoch_0(&node, &pocc, 0);
    wait("valid receipt settled", || node.is_task_settled("valid"));

    // The unused prepay comes back. The worker is paid the job cost plus the whole compute
    // pool; capacity was not measured, so that 40% rolls into the next epoch.
    assert_eq!(
        node.get_account(&client).unwrap().balance,
        CLIENT_BALANCE - FEE - cost
    );
    // The job and escrow records are deleted at settlement; the task status is the permanent
    // on-chain record (owner decision 2026-12-22).
    assert_eq!(node.task_status("valid").as_deref(), Some("settled"));
    assert_eq!(
        node.get_account(&pocc.owner_address()).unwrap().balance,
        owner_before + cost + COMPUTE_POOL
    );
    let worker = node.get_worker(&pocc.worker_id).unwrap();
    assert_eq!((worker.completed_tasks, worker.epoch_tokens), (1, 0));
    let epoch = node.get_epoch(0).unwrap();
    assert_eq!((epoch.total_receipts, epoch.total_tokens), (1, TOKENS));
    assert_eq!(
        node.get_current_epoch().unwrap().reward_budget,
        common::pocc::EPOCH_REWARD_BUDGET + (common::pocc::EPOCH_REWARD_BUDGET - COMPUTE_POOL)
    );
}

#[test]
fn test_a_settled_task_is_never_paid_twice() {
    let mut pocc = Pocc::new("worker-replay", 163);
    let client_key = key(152);
    let client = address(&client_key);
    let node = start(&mut pocc, &client);
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    wait("worker registered", || {
        node.get_worker(&pocc.worker_id).is_some()
    });
    let cost = TOKENS * PRICE_PER_TOKEN;
    assert!(
        node.submit_transaction(pocc.reserve(&client_key, 0, "job-1", cost, TOKENS))
            .is_ok()
    );
    wait("escrow", || node.get_escrow("job-1").is_some());

    // Two receipts for one task: the second is a replay once the first is anchored.
    let mempool = node.mempool();
    assert!(
        mempool
            .insert_receipt(pocc.receipt("job-1", &client, TOKENS))
            .is_ok()
    );
    wait("first anchor", || node.has_task("job-1"));
    assert!(
        mempool
            .insert_receipt(pocc.receipt("job-1", &client, TOKENS + 1))
            .is_ok()
    );
    let height = node.highest_committed_height().unwrap();
    wait("more blocks", || {
        node.highest_committed_height().unwrap() >= height + 5
    });
    assert_eq!(mempool.receipt_count(), 0, "the replay was evicted");

    close_epoch_0(&node, &pocc, 0);
    assert!(node.is_task_settled("job-1"));
    assert_eq!(
        node.get_account(&client).unwrap().balance,
        CLIENT_BALANCE - FEE - cost
    );
    assert_eq!(node.get_worker(&pocc.worker_id).unwrap().completed_tasks, 1);
}

#[test]
fn test_rewards_are_minted_only_by_governance_once_per_epoch() {
    let mut pocc = Pocc::new("worker-epoch", 164);
    let client = address(&key(153));
    let stranger: PqSigningKey = key(154);
    // Funded, so its rollover can only fail for lack of authority.
    let stranger_address = address(&stranger);
    let node = start_with(&mut pocc, &client, &[(stranger_address.as_str(), 1_000)]);

    // A stranger's and a worker owner's rollover never apply; neither does governance closing
    // an epoch that is not the current one.
    let mut rogue = miraset_chain::core::types::Transaction::new(
        address(&stranger),
        0,
        "system:epoch_manager",
        0,
        1,
    );
    rogue.payload = 0u64.to_be_bytes().to_vec();
    rogue.sign_with(&stranger, pocc.network, true);
    assert!(node.mempool().insert_tx(rogue).is_ok());
    assert!(node.mempool().insert_tx(pocc.close_epoch(0, 5)).is_ok());
    let height = node.highest_committed_height().unwrap_or(0);
    wait("blocks", || {
        node.highest_committed_height().unwrap_or(0) >= height + 5
    });
    let epoch = node.get_current_epoch().unwrap();
    assert_eq!(epoch.epoch_id, 0);

    // Governance closes epoch 0 with no tokens (its nonce 0 is unused: the wrong-epoch close
    // failed) once it has lasted EPOCH_SECONDS: nothing is paid, the whole budget rolls over.
    wait_epoch_over(&node);
    assert!(node.submit_transaction(pocc.close_epoch(0, 0)).is_ok());
    wait("epoch 1", || {
        node.get_current_epoch().map(|e| e.epoch_id) == Some(1)
    });
    let closed = node.get_epoch(0).unwrap().distribution.unwrap();
    assert!(closed.worker_rewards.values().all(|r| *r == 0));
    assert_eq!(closed.undistributed, common::pocc::EPOCH_REWARD_BUDGET);
    assert_eq!(
        node.get_current_epoch().unwrap().reward_budget,
        2 * common::pocc::EPOCH_REWARD_BUDGET
    );
}

/// Review H3: an epoch cannot close before `epoch_seconds` of block time — at admission, and in
/// execution for a close inserted straight into the mempool.
#[test]
fn test_an_epoch_cannot_close_early() {
    let mut pocc = Pocc::new("worker-early", 166);
    let client = address(&key(156));
    let params = miraset_chain::core::types::ProtocolParams {
        epoch_seconds: 3_600,
        ..pocc.params()
    };
    let node = start_params(&mut pocc, &client, &[], &params);
    let early = pocc.close_epoch(0, 0);
    assert!(node.submit_transaction(early.clone()).is_err());
    assert!(node.mempool().insert_tx(early).is_ok());
    let height = node.highest_committed_height().unwrap_or(0);
    wait("blocks", || {
        node.highest_committed_height().unwrap_or(0) >= height + 5
    });
    assert_eq!(node.get_current_epoch().unwrap().epoch_id, 0);
    assert_eq!(node.mempool().tx_count(), 0, "the early close was evicted");
    // Epoch 0 began at the first block's (real) time, not in 1970.
    let started = node.get_current_epoch().unwrap().start_timestamp;
    assert!(started > 1_700_000_000, "epoch 0 start {started}");
}

/// Receipts need a prepaid escrow. The allowance module is unchanged: a coordinator is named
/// by address, and a zero allowance is deleted.
#[test]
fn test_receipts_need_prepaid_escrow_and_allowances_stay_explicit() {
    let mut pocc = Pocc::new("worker-allowance", 167);
    let client_key = key(157);
    let client = address(&client_key);
    let node = start(&mut pocc, &client);
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    wait("worker registered", || {
        node.get_worker(&pocc.worker_id).is_some()
    });

    // No escrow: refused at admission and by execution.
    let unallowed = pocc.receipt("no-allowance", &client, TOKENS);
    assert!(node.submit_receipt(unallowed.clone()).is_err());
    assert!(node.mempool().insert_receipt(unallowed).is_ok());
    // An allowance for a key that is not a genesis coordinator is refused at admission.
    let mut stray = pocc.allow(&client_key, 0, 1_000);
    let mut action: miraset_chain::core::types::AllowanceAction =
        serde_json::from_slice(&stray.payload).unwrap();
    action.coordinator = address(&key(168));
    stray.payload = action.to_bytes().unwrap();
    stray.sign_with(&client_key, pocc.network, true);
    assert!(node.submit_transaction(stray).is_err());

    let height = node.highest_committed_height().unwrap();
    wait("blocks", || {
        node.highest_committed_height().unwrap() >= height + 5
    });
    assert!(!node.is_task_settled("no-allowance"));
    assert_eq!(node.get_account(&client).unwrap().balance, CLIENT_BALANCE);

    // Allowed, then revoked (0) before the receipt arrives: nothing is charged.
    allow(&node, &pocc, &client_key, 1_000);
    assert!(
        node.submit_transaction(pocc.allow(&client_key, 1, 0))
            .is_ok()
    );
    let coordinator = address(&pocc.coordinator);
    wait("revoked", || node.allowance(&client, &coordinator) == 0);
    // A revoked (zero) allowance leaves no entry in state (TODO 8.5.1 open item 5).
    let stored = node
        .block_tree_camera()
        .snapshot()
        .committed_app_state(&MirasetApp::allowance_key(&client, &coordinator));
    assert_eq!(stored, None, "a zero allowance is deleted, not stored");
    assert!(
        node.submit_receipt(pocc.receipt("after-revoke", &client, TOKENS))
            .is_err()
    );
    assert!(
        node.mempool()
            .insert_receipt(pocc.receipt("after-revoke", &client, TOKENS))
            .is_ok()
    );
    let height = node.highest_committed_height().unwrap();
    wait("blocks", || {
        node.highest_committed_height().unwrap() >= height + 5
    });
    assert!(!node.is_task_settled("after-revoke"));
    assert_eq!(
        node.get_account(&client).unwrap().balance,
        CLIENT_BALANCE - 2
    );
}

/// Review H1 (TODO 8.5.1): a worker that unbonds below the minimum settles no new receipts and
/// takes no compute reward for its earlier tokens; that share rolls over.
#[test]
fn test_unbonded_workers_settle_nothing_and_earn_no_compute_reward() {
    let mut pocc = Pocc::new("worker-leaving", 165);
    let client = address(&key(155));
    let node = start(&mut pocc, &client);
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    wait("worker registered", || {
        node.get_worker(&pocc.worker_id).is_some()
    });
    let cost = TOKENS * PRICE_PER_TOKEN;
    assert!(
        node.submit_transaction(pocc.reserve(&key(155), 0, "before-unbond", cost, TOKENS))
            .is_ok()
    );
    wait("escrow", || node.get_escrow("before-unbond").is_some());
    assert!(
        node.submit_receipt(pocc.receipt("before-unbond", &client, TOKENS))
            .is_ok()
    );
    wait("receipt anchored", || node.has_task("before-unbond"));

    let unbond = miraset_chain::core::types::WorkerBondAction::Unbond {
        worker_id: pocc.worker_id.clone(),
        amount: miraset_chain::core::types::MIN_WORKER_BOND,
    };
    let mut tx = miraset_chain::core::types::Transaction::new_worker_bond(
        pocc.owner_address(),
        1,
        1,
        unbond,
    )
    .unwrap();
    tx.sign_with(&pocc.worker_owner, pocc.network, true);
    assert!(node.submit_transaction(tx).is_ok());
    wait("unbonded", || {
        node.get_worker(&pocc.worker_id).is_some_and(|w| !w.active)
    });

    // Straight into the mempool: execution must refuse a receipt for an unbonded worker.
    assert!(
        node.mempool()
            .insert_receipt(pocc.receipt("after-unbond", &client, TOKENS))
            .is_ok()
    );
    let height = node.highest_committed_height().unwrap();
    wait("more blocks", || {
        node.highest_committed_height().unwrap() >= height + 5
    });
    assert!(!node.is_task_settled("after-unbond"));

    wait_epoch_over(&node);
    let owner_before = node.get_account(&pocc.owner_address()).unwrap().balance;
    assert!(node.submit_transaction(pocc.close_epoch(0, 0)).is_ok());
    wait("epoch 1", || {
        node.get_current_epoch().map(|e| e.epoch_id) == Some(1)
    });
    let closed = node.get_epoch(0).unwrap().distribution.unwrap();
    assert_eq!(closed.worker_rewards.get(&pocc.worker_id), Some(&0));
    assert_eq!(closed.undistributed, common::pocc::EPOCH_REWARD_BUDGET);
    // The owner gets the job cost and the unbonded bond back at the close, and no protocol reward.
    assert_eq!(
        node.get_account(&pocc.owner_address()).unwrap().balance,
        owner_before + cost + miraset_chain::core::types::MIN_WORKER_BOND
    );
    assert!(node.is_task_settled("before-unbond"));
}

/// At base-unit scale (1 MIR = 10^6 base units) even the minimal slash rate of 1 bp burns a
/// nonzero penalty on the minimum bond; the round-to-zero cases of `worker_slash_amount` are
/// covered by its unit tests. The upheld challenge still marks the penalty and records it.
#[test]
fn test_upheld_challenge_with_minimal_slash_rate_records_the_rounded_penalty() {
    use miraset_chain::core::types::{ChallengeReason, MIN_WORKER_BOND, SlashCause};

    let mut pocc = Pocc::new("worker-zero-slash", 180);
    let client_key = key(181);
    let client = address(&client_key);
    let coordinator = address(&pocc.coordinator);
    let params = miraset_chain::core::types::ProtocolParams {
        max_slash_bps: 1,
        ..pocc.params()
    };
    let node = start_params(
        &mut pocc,
        &client,
        &[(coordinator.as_str(), 1_000)],
        &params,
    );
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    wait("worker registered", || {
        node.get_worker(&pocc.worker_id).is_some()
    });
    let cost = TOKENS * PRICE_PER_TOKEN;
    assert!(
        node.submit_transaction(pocc.reserve(&client_key, 0, "zero", cost, TOKENS))
            .is_ok()
    );
    wait("escrow", || node.get_escrow("zero").is_some());
    assert!(
        node.submit_receipt(pocc.receipt("zero", &client, TOKENS))
            .is_ok()
    );
    wait("anchored", || node.has_task("zero"));

    assert!(
        node.submit_transaction(pocc.challenge(
            &pocc.coordinator,
            0,
            "zero",
            ChallengeReason::CoordinatorRetract
        ))
        .is_ok()
    );
    wait("penalty marked", || {
        node.get_worker(&pocc.worker_id)
            .is_some_and(|w| w.penalty_marked)
    });
    let penalty = MIN_WORKER_BOND / 10_000;
    let worker = node.get_worker(&pocc.worker_id).unwrap();
    assert_eq!(worker.stake, MIN_WORKER_BOND - penalty);
    let slashes = node.get_worker_slashes(&pocc.worker_id).unwrap().unwrap();
    assert_eq!(slashes.len(), 1);
    assert_eq!(
        (slashes[0].amount, slashes[0].stake_after),
        (penalty, MIN_WORKER_BOND - penalty)
    );
    assert!(matches!(slashes[0].cause, SlashCause::Challenge { .. }));
}

/// An unproven challenge does nothing. A coordinator retract is proven (SOW §8.3): the bond
/// loses the 10% base, the job is not paid, and the whole prepay is refunded.
#[test]
fn test_upheld_challenge_refunds_escrow_and_slashes_ten_percent() {
    use miraset_chain::core::types::{ChallengeReason, MIN_WORKER_BOND};

    let mut pocc = Pocc::new("worker-challenge", 170);
    let client_key = key(171);
    let client = address(&client_key);
    let coordinator = address(&pocc.coordinator);
    let stranger = key(172);
    let stranger_addr = address(&stranger);
    let node = start_with(
        &mut pocc,
        &client,
        &[
            (coordinator.as_str(), 1_000),
            (stranger_addr.as_str(), 1_000),
        ],
    );
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    wait("worker registered", || {
        node.get_worker(&pocc.worker_id).is_some()
    });
    let owner_after_register = node.get_account(&pocc.owner_address()).unwrap().balance;
    let cost = TOKENS * PRICE_PER_TOKEN;
    let extra = 15;
    assert!(
        node.submit_transaction(pocc.reserve(&client_key, 0, "disputed", cost + extra, TOKENS))
            .is_ok()
    );
    wait("escrow", || node.get_escrow("disputed").is_some());
    assert!(
        node.submit_receipt(pocc.receipt("disputed", &client, TOKENS))
            .is_ok()
    );
    wait("anchored", || node.has_task("disputed"));

    assert!(
        node.submit_transaction(pocc.challenge(
            &stranger,
            0,
            "disputed",
            ChallengeReason::HashMismatch
        ))
        .is_ok()
    );
    let height = node.highest_committed_height().unwrap();
    wait("spurious challenge evicted", || {
        node.highest_committed_height().unwrap() >= height + 2 && node.mempool().tx_count() == 0
    });
    assert_eq!(
        node.get_worker(&pocc.worker_id).unwrap().stake,
        MIN_WORKER_BOND
    );

    assert!(
        node.submit_transaction(pocc.challenge(
            &pocc.coordinator,
            0,
            "disputed",
            ChallengeReason::CoordinatorRetract
        ))
        .is_ok()
    );
    let penalty = MIN_WORKER_BOND / 10;
    wait("slashed", || {
        node.get_worker(&pocc.worker_id).map(|w| w.stake) == Some(MIN_WORKER_BOND - penalty)
    });
    assert!(!node.get_worker(&pocc.worker_id).unwrap().active);
    // Only the upheld challenge is on record, with its task and reason.
    let slashes = node.get_worker_slashes(&pocc.worker_id).unwrap().unwrap();
    assert_eq!(slashes.len(), 1);
    assert_eq!(slashes[0].amount, penalty);
    assert_eq!(slashes[0].stake_after, MIN_WORKER_BOND - penalty);
    assert_eq!(
        slashes[0].cause,
        miraset_chain::core::types::SlashCause::Challenge {
            task_id: "disputed".to_string(),
            reason: ChallengeReason::CoordinatorRetract,
        }
    );

    close_epoch_0(&node, &pocc, 0);
    assert!(!node.is_task_settled("disputed"));
    assert_eq!(node.task_status("disputed").as_deref(), Some("refunded"));
    assert_eq!(
        node.get_account(&client).unwrap().balance,
        CLIENT_BALANCE - FEE
    );
    assert_eq!(
        node.get_account(&pocc.owner_address()).unwrap().balance,
        owner_after_register
    );
    assert_eq!(node.get_worker(&pocc.worker_id).unwrap().completed_tasks, 0);
    let closed = node.get_epoch(0).unwrap().distribution.unwrap();
    assert_eq!(closed.undistributed, common::pocc::EPOCH_REWARD_BUDGET);
}

/// A self-reported epoch snapshot does not turn the 40% capacity pool on (owner decision
/// 2026-12-22, vault ADR-0025): until measured capacity exists, the pool rolls over and the
/// worker earns only the compute pool. Registration VRAM does not either.
#[test]
fn test_self_reported_capacity_snapshot_rolls_the_capacity_pool_over() {
    let mut pocc = Pocc::new("worker-capacity", 169);
    let client_key = key(159);
    let client = address(&client_key);
    let node = start(&mut pocc, &client);
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    wait("worker registered", || {
        node.get_worker(&pocc.worker_id).is_some()
    });
    assert!(
        node.submit_transaction(pocc.report_capacity(1, 0, 10_000, 80))
            .is_ok()
    );
    wait("capacity snapshot", || {
        node.get_worker(&pocc.worker_id)
            .is_some_and(|w| w.capacity_reported && w.measured_vram_gib == 80)
    });
    let cost = TOKENS * PRICE_PER_TOKEN;
    assert!(
        node.submit_transaction(pocc.reserve(&client_key, 0, "measured", cost, TOKENS))
            .is_ok()
    );
    wait("escrow", || node.get_escrow("measured").is_some());
    assert!(
        node.submit_receipt(pocc.receipt("measured", &client, TOKENS))
            .is_ok()
    );
    wait("anchored", || node.has_task("measured"));
    let owner_before = node.get_account(&pocc.owner_address()).unwrap().balance;

    close_epoch_0(&node, &pocc, 0);
    let closed = node.get_epoch(0).unwrap().distribution.unwrap();
    assert_eq!(
        closed.worker_rewards.get(&pocc.worker_id),
        Some(&common::pocc::COMPUTE_POOL)
    );
    assert_eq!(
        closed.undistributed,
        common::pocc::EPOCH_REWARD_BUDGET - common::pocc::COMPUTE_POOL
    );
    assert_eq!(
        node.get_account(&pocc.owner_address()).unwrap().balance,
        owner_before + cost + common::pocc::COMPUTE_POOL
    );
}

/// An Open escrow with no receipt is refunded when the epoch closes, and a client can cancel
/// one earlier without waiting for that close.
#[test]
fn test_unused_open_escrow_is_refunded_or_cancellable() {
    use miraset_chain::core::types::EscrowStatus;

    let mut pocc = Pocc::new("worker-escrow-refund", 173);
    let client_key = key(174);
    let client = address(&client_key);
    let node = start(&mut pocc, &client);
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    wait("worker registered", || {
        node.get_worker(&pocc.worker_id).is_some()
    });

    let cost = TOKENS * PRICE_PER_TOKEN;
    assert!(
        node.submit_transaction(pocc.reserve(&client_key, 0, "orphan", cost, TOKENS))
            .is_ok()
    );
    wait("orphan escrow", || node.get_escrow("orphan").is_some());
    assert!(
        node.submit_transaction(pocc.reserve(&client_key, 1, "cancel-me", cost, TOKENS))
            .is_ok()
    );
    wait("cancel escrow", || node.get_escrow("cancel-me").is_some());
    assert_eq!(
        node.get_account(&client).unwrap().balance,
        CLIENT_BALANCE - 2 * (FEE + cost)
    );

    assert!(
        node.submit_transaction(pocc.cancel_escrow(&client_key, 2, "cancel-me"))
            .is_ok()
    );
    wait("cancelled", || {
        node.get_escrow("cancel-me")
            .is_some_and(|e| e.status == EscrowStatus::Refunded)
    });
    assert_eq!(
        node.get_account(&client).unwrap().balance,
        CLIENT_BALANCE - 2 * (FEE + cost) - FEE + cost
    );

    close_epoch_0(&node, &pocc, 0);
    // The refunded orphan escrow's record is deleted; its balance return is asserted below.
    assert!(node.get_escrow("orphan").is_none());
    assert_eq!(
        node.get_account(&client).unwrap().balance,
        CLIENT_BALANCE - 2 * FEE - FEE
    );
}

/// Escrow and receipt can share one block once both are pooled: admission accepts a pending
/// covering escrow, and execution applies transactions before receipts.
#[test]
fn test_escrow_and_receipt_can_land_in_the_same_block() {
    let mut pocc = Pocc::new("worker-same-block", 175);
    let client_key = key(176);
    let client = address(&client_key);
    let node = start(&mut pocc, &client);
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    wait("worker registered", || {
        node.get_worker(&pocc.worker_id).is_some()
    });

    let cost = TOKENS * PRICE_PER_TOKEN;
    let mempool = node.mempool();
    assert!(
        mempool
            .insert_tx(pocc.reserve(&client_key, 0, "same-block", cost, TOKENS))
            .is_ok()
    );
    assert!(
        mempool
            .pending_escrow(&client, "same-block")
            .is_some_and(|e| e.amount == cost)
    );
    assert!(
        node.submit_receipt(pocc.receipt("same-block", &client, TOKENS))
            .is_ok()
    );
    wait("same-block anchored", || node.has_task("same-block"));
    assert_eq!(node.task_status("same-block").as_deref(), Some("submitted"));
    assert!(!node.is_task_settled("same-block"));
}

/// While a closed epoch settles over many blocks, the node still admits the next epoch's escrows
/// and receipts, and refuses a second close. Before 2026-12-22's rule change it refused every
/// receipt until the settlement ended.
#[test]
fn test_the_node_admits_new_work_while_the_old_epoch_settles() {
    use miraset_chain::core::types::{EpochStatus, ProtocolParams};
    // One record per block and a block per second when idle: about 12 s of settling.
    const UNUSED: u64 = 12;

    let mut pocc = Pocc::new("worker-settling", 190);
    let client_key = key(191);
    let client = address(&client_key);
    let params = ProtocolParams {
        close_records_per_block: 1,
        ..pocc.params()
    };
    let node = start_params(&mut pocc, &client, &[], &params);
    node.submit_transaction(pocc.register(0)).unwrap();
    for nonce in 0..UNUSED {
        let escrow = pocc.reserve(&client_key, nonce, &format!("unused-{nonce}"), 1, 1);
        node.submit_transaction(escrow).unwrap();
    }
    wait("escrows", || {
        node.get_escrow(&format!("unused-{}", UNUSED - 1)).is_some()
    });
    wait_epoch_over(&node);
    node.submit_transaction(pocc.close_epoch(0, 0)).unwrap();
    wait("epoch 1", || {
        node.get_current_epoch().map(|e| e.epoch_id) == Some(1)
    });
    let settling = || node.get_epoch(0).unwrap().status == EpochStatus::Closing;

    let cost = TOKENS * PRICE_PER_TOKEN;
    let escrow = pocc.reserve(&client_key, UNUSED, "new", cost, TOKENS);
    node.submit_transaction(escrow).unwrap();
    let mut receipt = pocc.receipt("new", &client, TOKENS);
    receipt.epoch_id = 1;
    receipt.seal_anchor();
    pocc.sign(&mut receipt);
    node.submit_receipt(receipt).unwrap();
    assert!(node.submit_transaction(pocc.close_epoch(1, 0)).is_err());
    assert!(node.submit_transaction(pocc.close_epoch(1, 1)).is_err());
    wait("the receipt is anchored", || node.has_task("new"));
    assert!(settling(), "the settlement outlasts the admission");

    wait("epoch 0 settled", || !settling());
    assert_eq!(
        node.get_account(&client).unwrap().balance,
        CLIENT_BALANCE - (UNUSED + 1) * FEE - cost
    );
}
