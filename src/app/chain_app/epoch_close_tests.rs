//! Closing an epoch: the state it writes is pinned byte for byte, so a faster implementation
//! cannot change what validators commit to.

use super::*;
use crate::core::types::{
    ChallengeAction, ChallengeReason, ComputeReceipt, EpochInfo, EscrowCancel, EscrowReserve,
    EscrowStatus, JobEscrow, MIN_WORKER_BOND, PendingJob, WorkerInfo,
};
use crate::crypto::PqSigningKey;
use crate::node::init_genesis_with_params;
use crate::storage::MemKVStore;
use hotstuff_rs::block_tree::accessors::internal::{BlockTreeSingleton, BlockTreeWriteBatch};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const EPOCH_START: u64 = 1_000;
const CLOSE_MS: u64 = 10_000_000;
const JOBS: usize = 200;
const WORKERS: usize = 3;
const CLIENTS: usize = 7;

fn key(seed: u8) -> PqSigningKey {
    PqSigningKey::from_seed(&[seed; 32])
}

fn worker(index: usize) -> WorkerInfo {
    WorkerInfo {
        worker_id: format!("worker-{index}"),
        stake: MIN_WORKER_BOND,
        completed_tasks: 5,
        rewards_accumulated: 11,
        active: true,
        vram_gib: 24,
        uptime_bps: 10_000,
        epoch_tokens: 0,
        owner_address: format!("owner-{index}"),
        endpoint: String::new(),
        unbonding: index as u64,
        capacity_reported: index == 0,
        capacity_epoch: 0,
        measured_uptime_bps: 9_000,
        measured_vram_gib: 24,
        penalty_marked: index == 1,
        penalized_epoch: 0,
    }
}

/// Client 0 has a key, so it can send transactions.
fn client(index: usize) -> String {
    match index {
        0 => key(3).address(),
        _ => format!("client-{index}"),
    }
}

/// The records of job `index`: most settle, some were challenged, some never got a receipt and
/// some were cancelled by the client.
fn job(index: usize) -> (String, Option<PendingJob>, JobEscrow) {
    let task_id = format!("task-{index:06}");
    let client = client(index % CLIENTS);
    let worker_id = format!("worker-{}", index % WORKERS);
    let has_receipt = index % 11 != 3;
    let escrow = JobEscrow {
        client: client.clone(),
        amount: 100,
        max_tokens: 50,
        model_id: "model".into(),
        request_hash: format!("req-{index}"),
        assigned_worker: worker_id.clone(),
        status: match (has_receipt, index % 2) {
            (true, _) => EscrowStatus::Reserved,
            (false, 0) => EscrowStatus::Open,
            (false, _) => EscrowStatus::Refunded,
        },
        epoch_id: 0,
    };
    let tokens = (index % 50) as u64 + 1;
    let pending = PendingJob {
        task_id: task_id.clone(),
        client,
        worker_id,
        owner: format!("owner-{}", index % WORKERS),
        coordinator: "coordinator".into(),
        tokens,
        cost: tokens * 2,
        model_id: "model".into(),
        request_hash: format!("req-{index}"),
        response_stream_hash: format!("resp-{index}"),
        epoch_id: 0,
        timestamp_start: EPOCH_START,
        timestamp_end: EPOCH_START + 1,
        price_per_token: 2,
        worker_pubkey: "ab".repeat(1985),
        proof_hash: "cd".repeat(32),
        submitted_at: EPOCH_START + 2,
        challenged: index % 9 == 4,
    };
    (task_id, has_receipt.then_some(pending), escrow)
}

/// Committed state of an epoch with `jobs` jobs, ready to close.
fn seed<K: KVStore>(store: K, jobs: usize) -> BlockTreeSingleton<K> {
    let governance = key(1);
    let params = ProtocolParams {
        governance: vec![governance.public_key().to_hex()],
        price_per_token: 2,
        epoch_reward_budget: 1_000_000,
        // Longer than the epoch, so each receipt has its own challenge window.
        submit_window_seconds: 100_000,
        challenge_window_seconds: 100_000,
        ..ProtocolParams::default()
    };
    let owner_balance = 1_000;
    let accounts: Vec<(String, u64)> = (0..WORKERS)
        .map(|i| (format!("owner-{i}"), owner_balance))
        .chain([(governance.address(), 1_000), (client(0), 1_000)])
        .collect();
    let accounts: Vec<(&str, u64)> = accounts.iter().map(|(a, b)| (a.as_str(), *b)).collect();
    let validators = [(key(2).public_key().clone(), 1)];
    init_genesis_with_params(store.clone(), 1337, &validators, &accounts, &params);

    let mut batch = BlockTreeWriteBatch::new_unsafe();
    let mut put = |key: Vec<u8>, value: Vec<u8>| batch.set_committed_app_state(&key, &value);
    let (mut job_ids, mut escrow_ids) = (Vec::new(), Vec::new());
    for index in 0..jobs {
        let (id, pending, escrow) = job(index);
        put(
            MirasetApp::escrow_key(&id),
            serde_json::to_vec(&escrow).unwrap(),
        );
        if let Some(pending) = pending {
            put(MirasetApp::job_key(&id), pending.to_bytes().unwrap());
            put(MirasetApp::task_key(&id), b"submitted".to_vec());
            job_ids.push(id.clone());
        }
        escrow_ids.push(id);
    }
    let json = |ids: &Vec<String>| serde_json::to_vec(ids).unwrap();
    put(MirasetApp::epoch_jobs_key(0), json(&job_ids));
    put(MirasetApp::epoch_escrows_key(0), json(&escrow_ids));
    let worker_ids: Vec<String> = (0..WORKERS).map(|i| worker(i).worker_id).collect();
    put(b"workers:all_ids".to_vec(), json(&worker_ids));
    for index in 0..WORKERS {
        let worker = worker(index);
        put(
            MirasetApp::worker_key(&worker.worker_id),
            serde_json::to_vec(&worker).unwrap(),
        );
    }
    let mut epoch = EpochInfo::new(0, EPOCH_START, 1_000_000);
    epoch.total_receipts = job_ids.len() as u64;
    put(MirasetApp::current_epoch_key(), epoch.to_bytes().unwrap());
    put(
        MirasetApp::chain_time_key(),
        (CLOSE_MS - 1_000).to_be_bytes().to_vec(),
    );
    // SAFETY: the test owns the store; no replica runs on it.
    let mut tree = unsafe { BlockTreeSingleton::new_unsafe(store) };
    tree.write(batch);
    tree
}

fn system_tx(
    sender: &PqSigningKey,
    nonce: u64,
    recipient: &str,
    amount: u64,
    payload: Vec<u8>,
) -> Transaction {
    let mut tx = Transaction::new(sender.address(), nonce, recipient, amount, 1);
    tx.payload = payload;
    tx.sign_with(sender, TEST_NETWORK, true);
    tx
}

fn close_tx() -> Transaction {
    let epoch_id = 0u64.to_be_bytes().to_vec();
    system_tx(&key(1), 0, "system:epoch_manager", 0, epoch_id)
}

fn escrow_tx(nonce: u64, job_id: &str) -> Transaction {
    let action = EscrowReserve {
        job_id: job_id.into(),
        max_tokens: 5,
        model_id: "model".into(),
        request_hash: "req".into(),
        assigned_worker: "worker-0".into(),
    };
    let payload = action.to_bytes().unwrap();
    system_tx(&key(3), nonce, "system:escrow", 10, payload)
}

/// State commitment and [`state_digest`] after a block with `transactions`.
fn execute(transactions: Vec<Transaction>) -> (String, String) {
    let tree = seed(MemKVStore::new(), JOBS);
    let payload =
        BlockPayload::new(transactions, Vec::<ComputeReceipt>::new()).with_timestamp_ms(CLOSE_MS);
    let (updates, root) = {
        let view = tree.app_view(None).unwrap();
        MirasetApp::compute_state_updates_with_commitment(&view, &payload, TEST_NETWORK).unwrap()
    };
    (hex::encode(root), state_digest(tree, &updates, JOBS))
}

/// SHA-256 of what the state holds, after `updates` are committed, for every record of the
/// epoch and every key written.
fn state_digest<K: KVStore>(
    mut tree: BlockTreeSingleton<K>,
    updates: &AppStateUpdates,
    jobs: usize,
) -> String {
    let mut keys: BTreeSet<Vec<u8>> = updates.inserts().map(|(key, _)| key.clone()).collect();
    for index in 0..jobs {
        let id = job(index).0;
        keys.extend([
            MirasetApp::job_key(&id),
            MirasetApp::escrow_key(&id),
            MirasetApp::task_key(&id),
        ]);
    }
    keys.extend([
        MirasetApp::epoch_jobs_key(0),
        MirasetApp::epoch_escrows_key(0),
    ]);
    let mut batch = BlockTreeWriteBatch::new_unsafe();
    batch.apply_app_state_updates(updates);
    tree.write(batch);
    let mut hasher = Sha256::new();
    for key in keys {
        let value = tree.committed_app_state(&key).unwrap_or_default();
        for part in [key, value] {
            hasher.update((part.len() as u64).to_be_bytes());
            hasher.update(part);
        }
    }
    hex::encode(hasher.finalize())
}

// The expected values below were recorded by running these tests on the code before the first
// optimization of the epoch close (e2c35ff). They change only with the consensus rules.

#[test]
fn closing_an_epoch_writes_exactly_the_recorded_state() {
    let (root, state) = execute(vec![close_tx()]);
    assert_eq!(
        root,
        "dcbaf6d9de5efbefaa00fd25606b64b09987100589a2438e9f6d95ab6aa9c4d3"
    );
    assert_eq!(
        state,
        "2908a24a6ec2bef1127ac7b8e487971255b114b41813fabc50871729ce734595"
    );
}

/// Records of the closing epoch that the same block changed before the close, and new ones after
/// it, take their place in the state as they did before.
#[test]
fn closing_an_epoch_between_other_job_calls_writes_exactly_the_recorded_state() {
    let client = key(3);
    let challenge = ChallengeAction {
        task_id: job(1).0,
        reason: ChallengeReason::HashMismatch,
    };
    let cancel = EscrowCancel { job_id: job(14).0 };
    let (root, state) = execute(vec![
        system_tx(
            &client,
            0,
            "system:challenge",
            0,
            challenge.to_bytes().unwrap(),
        ),
        system_tx(
            &client,
            1,
            "system:escrow_cancel",
            0,
            cancel.to_bytes().unwrap(),
        ),
        escrow_tx(2, "locked-before-the-close"),
        close_tx(),
        escrow_tx(3, "locked-after-the-close"),
    ]);
    assert_eq!(
        root,
        "940ab1df3651f20d6ed53149628fa8f2587fc79c5ffa4c36a5f95649906eaa7a"
    );
    assert_eq!(
        state,
        "522f7f08a1bbae9a410b23965b92a6486590e329b04005c09d99ae5c5b7cf060"
    );
}

/// Scaling, without a clock: a system call after the close, tried on a copy of the block's
/// state, shares the closed records instead of copying them.
#[test]
fn a_system_call_after_the_close_does_not_copy_the_closed_records() {
    let tree = seed(MemKVStore::new(), JOBS);
    let view = tree.app_view(None).unwrap();
    let mut execution = BlockExecution::new(&view, TEST_NETWORK);
    execution.set_block_time(&view, CLOSE_MS).unwrap();
    assert!(execution.try_transaction(&view, &close_tx()));
    let closed = execution.closed_records();
    assert!(execution.try_transaction(&view, &escrow_tx(0, "after")));
    // A closed escrow is still found: its id cannot be locked again.
    assert!(!execution.try_transaction(&view, &escrow_tx(1, &job(0).0)));
    assert!(std::sync::Arc::ptr_eq(&closed, &execution.closed_records()));
}
