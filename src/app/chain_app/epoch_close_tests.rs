//! Closing an epoch: the state it writes is pinned byte for byte, so a faster implementation
//! cannot change what validators commit to.

use super::*;
use crate::core::types::{
    ChallengeAction, ChallengeReason, ComputeReceipt, EpochInfo, EpochStatus, EscrowCancel,
    EscrowReserve, EscrowStatus, JobEscrow, MIN_WORKER_BOND, PendingJob, WorkerInfo,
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
        ..WorkerInfo::default()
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
        // Job 1's escrow names a different worker, so its assignment mismatch is provable and the
        // challenge tests can uphold one (HashMismatch needs the receipt key, not stored).
        assigned_worker: if index == 1 {
            "worker-other".into()
        } else {
            worker_id.clone()
        },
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
        proof_hash: "cd".repeat(32),
        submitted_at: EPOCH_START + 2,
        challenged: index % 9 == 4,
    };
    (task_id, has_receipt.then_some(pending), escrow)
}

/// Committed state of an epoch with `jobs` jobs, ready to close.
fn seed<K: KVStore>(store: K, jobs: usize) -> BlockTreeSingleton<K> {
    seed_with_close_budget(
        store,
        jobs,
        ProtocolParams::default().close_records_per_block,
    )
}

/// `seed`, with the per-block close budget set explicitly: a small budget exercises the
/// multi-block close.
fn seed_with_close_budget<K: KVStore>(
    store: K,
    jobs: usize,
    close_budget: u64,
) -> BlockTreeSingleton<K> {
    let governance = key(1);
    let params = ProtocolParams {
        governance: vec![governance.public_key().to_hex()],
        price_per_token: 2,
        epoch_reward_budget: 1_000_000,
        close_records_per_block: close_budget,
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
    for (seq, id) in job_ids.iter().enumerate() {
        put(
            MirasetApp::epoch_job_entry_key(0, seq as u64),
            id.as_bytes().to_vec(),
        );
    }
    put(
        MirasetApp::epoch_jobs_key(0),
        (job_ids.len() as u64).to_be_bytes().to_vec(),
    );
    for (seq, id) in escrow_ids.iter().enumerate() {
        put(
            MirasetApp::epoch_escrow_entry_key(0, seq as u64),
            id.as_bytes().to_vec(),
        );
    }
    put(
        MirasetApp::epoch_escrows_key(0),
        (escrow_ids.len() as u64).to_be_bytes().to_vec(),
    );
    let worker_ids: Vec<String> = (0..WORKERS).map(|i| worker(i).worker_id).collect();
    put(
        b"workers:all_ids".to_vec(),
        serde_json::to_vec(&worker_ids).unwrap(),
    );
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
    let receipt_jobs = (0..jobs).filter(|index| index % 11 != 3).count();
    for seq in 0..receipt_jobs {
        keys.insert(MirasetApp::epoch_job_entry_key(0, seq as u64));
    }
    for seq in 0..jobs {
        keys.insert(MirasetApp::epoch_escrow_entry_key(0, seq as u64));
    }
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
        "16619ae57299860caec00f986dd5324ded5c228d4c92b47b7d4deb82129b3dcd"
    );
    assert_eq!(
        state,
        "c802c69a5ea86e6cb6636c63d1bf3dd30116fbe4c0d8366491e9d9421eeca568"
    );
}

/// Records of the closing epoch that the same block changed before the close, and new ones after
/// it, take their place in the state as they did before.
#[test]
fn closing_an_epoch_between_other_job_calls_writes_exactly_the_recorded_state() {
    let client = key(3);
    let challenge = ChallengeAction {
        task_id: job(1).0,
        reason: ChallengeReason::AssignmentMismatch,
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
        "f3226421098541cdd870d04a74db662bde25285419c99daa79239f8b5bfb6eff"
    );
    assert_eq!(
        state,
        "7ea71a65816a328ab0791412626355f7c41dd137995d92f0bc2b1c91621aa8cb"
    );
}

/// A job of a closed epoch is still known: its id cannot be locked again, neither while its
/// records wait for settlement nor after they are deleted.
#[test]
fn a_settled_job_id_cannot_be_locked_again() {
    // Budget 1 settles job 0 in the close block and leaves the rest for later.
    let mut tree = seed_with_close_budget(MemKVStore::new(), JOBS, 1);
    execute_block(&mut tree, vec![close_tx()], CLOSE_MS);
    let view = tree.app_view(None).unwrap();
    assert!(view.app_state(&MirasetApp::escrow_key(&job(0).0)).is_none());
    assert!(view.app_state(&MirasetApp::escrow_key(&job(1).0)).is_some());
    let mut execution = BlockExecution::new(&view, TEST_NETWORK);
    execution.set_block_time(&view, CLOSE_MS + 1).unwrap();
    for index in [0, 1] {
        assert!(!execution.try_transaction(&view, &escrow_tx(0, &job(index).0)));
    }
    assert!(execution.try_transaction(&view, &escrow_tx(0, "new")));
}

/// Execute one block on `tree`, commit its updates and return epoch 0 afterwards.
fn execute_block<K: KVStore>(
    tree: &mut BlockTreeSingleton<K>,
    transactions: Vec<Transaction>,
    timestamp_ms: u64,
) -> EpochInfo {
    let payload = BlockPayload::new(transactions, Vec::<ComputeReceipt>::new())
        .with_timestamp_ms(timestamp_ms);
    let (updates, _root) = {
        let view = tree.app_view(None).unwrap();
        MirasetApp::compute_state_updates_with_commitment(&view, &payload, TEST_NETWORK).unwrap()
    };
    let mut batch = BlockTreeWriteBatch::new_unsafe();
    batch.apply_app_state_updates(&updates);
    tree.write(batch);
    let view = tree.app_view(None).unwrap();
    MirasetApp::read_epoch(&view, 0).unwrap()
}

/// A close larger than one block's budget settles in index order across blocks, also empty ones,
/// while the next epoch is already open.
#[test]
fn a_large_close_settles_in_batches_while_the_next_epoch_is_open() {
    const N: u64 = 50;
    let mut tree = seed_with_close_budget(MemKVStore::new(), JOBS, N);
    // The job index holds the jobs with a receipt, the escrow index every job.
    let receipt_jobs = (0..JOBS).filter(|index| index % 11 != 3).count() as u64;
    let total = receipt_jobs + JOBS as u64;
    let mut time = CLOSE_MS;

    let mut closed = execute_block(&mut tree, vec![close_tx()], time);
    let mut blocks = 1;
    while closed.status == EpochStatus::Closing {
        assert_eq!(closed.close_cursor, N * blocks);
        let current = MirasetApp::read_current_epoch(&tree.app_view(None).unwrap());
        assert_eq!((current.epoch_id, current.status), (1, EpochStatus::Active));
        time += 1_000;
        closed = execute_block(&mut tree, Vec::new(), time);
        blocks += 1;
        assert!(blocks <= 100, "the close never finishes");
    }
    assert_eq!(closed.status, EpochStatus::Finalized);
    // Every block but the last settled exactly N records; the last settled the remainder.
    assert_eq!(blocks, total.div_ceil(N));
}
