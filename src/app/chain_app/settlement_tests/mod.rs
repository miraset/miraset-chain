//! Rules for work, challenges and bonds around an epoch close.

mod sim;

use super::*;
use crate::core::types::{EpochStatus, MAX_EMISSION, MIN_WORKER_BOND};
use sim::{BUDGET, COST, EPOCH_SECONDS, PREPAY, Sim, TOKENS};

/// 60% of the budget: what the compute pool pays when any token is eligible.
const COMPUTE_POOL: u64 = BUDGET * 6 / 10;
/// Jobs that keep a settlement of one record per block going for a while.
const FILLER: usize = 6;

/// Epoch 0 with `FILLER` settled jobs of `worker-0`, closed; one record settles per block, so the
/// settlement is still running afterwards.
fn closing(params: ProtocolParams) -> Sim {
    let mut sim = Sim::with_params(params);
    let jobs: Vec<String> = (0..FILLER).map(|i| format!("old-{i}")).collect();
    let escrows = jobs.iter().map(|job| sim.escrow(job, 0)).collect();
    let now = sim.now;
    let receipts = jobs.iter().map(|job| sim.receipt(job, 0, now)).collect();
    sim.block(escrows, receipts);
    sim.wait_until_closable();
    let close = sim.close(0);
    sim.block(vec![close], vec![]);
    assert_eq!(sim.epoch(0).status, EpochStatus::Closing);
    sim
}

/// One settlement record per block; each receipt has its own challenge window.
fn slow() -> ProtocolParams {
    ProtocolParams {
        close_records_per_block: 1,
        submit_window_seconds: EPOCH_SECONDS,
        challenge_window_seconds: EPOCH_SECONDS / 2,
        ..ProtocolParams::default()
    }
}

/// One settlement record per block; both windows fit in the epoch, so they are global.
fn slow_with_global_windows() -> ProtocolParams {
    ProtocolParams {
        close_records_per_block: 1,
        submit_window_seconds: EPOCH_SECONDS / 2,
        challenge_window_seconds: EPOCH_SECONDS / 4,
        ..ProtocolParams::default()
    }
}

#[test]
fn the_next_epoch_is_current_as_soon_as_the_close_commits() {
    let mut sim = closing(slow());
    let next = sim.current();
    assert_eq!((next.epoch_id, next.status), (1, EpochStatus::Active));
    assert_eq!(next.start_timestamp, sim.now);
    assert!(sim.settle(0) >= FILLER as u64);
    assert_eq!(sim.current().start_timestamp, next.start_timestamp);
}

/// H1, H2: jobs locked and computed while the old epoch settles are anchored and paid.
#[test]
fn work_done_during_a_settlement_is_accepted_and_paid() {
    let mut sim = closing(slow());
    let escrow = sim.escrow("new", 1);
    let started = sim.now;
    let receipt = sim.receipt_for_epoch("new", 1, started, 1);
    sim.block(vec![escrow], vec![receipt]);
    assert_eq!(sim.epoch(0).status, EpochStatus::Closing);

    // Work begun during the settlement and reported after it ended is as good.
    let late = sim.escrow("late", 1);
    sim.block(vec![late], vec![]);
    let started = sim.now;
    sim.settle(0);
    let receipt = sim.receipt_for_epoch("late", 1, started, 1);
    sim.block(vec![], vec![receipt]);

    let before = sim.balance(&sim.owners[1].address());
    sim.wait_until_closable();
    let close = sim.close(1);
    sim.block(vec![close], vec![]);
    sim.settle(1);
    assert_eq!(sim.status("new").as_deref(), Some("settled"));
    assert_eq!(sim.status("late").as_deref(), Some("settled"));
    assert_eq!(sim.epoch(1).total_receipts, 2);
    // Epoch 1's budget holds what epoch 0 did not pay: 40% of its own.
    let reward = (BUDGET + BUDGET - COMPUTE_POOL) * 6 / 10;
    assert_eq!(
        sim.balance(&sim.owners[1].address()),
        before + 2 * COST + reward
    );
}

/// H3: bond that begins to unbond after the close backs the new epoch's work until that epoch
/// settles, so an upheld challenge against it still burns.
#[test]
fn bond_unbonded_during_a_settlement_stays_slashable_for_the_new_epoch() {
    let mut sim = closing(slow_with_global_windows());
    let escrow = sim.escrow("bad", 1);
    let receipt = sim.receipt_for_epoch("bad", 1, sim.now, 1);
    sim.block(vec![escrow], vec![receipt]);
    let unbond = sim.unbond(1, MIN_WORKER_BOND);
    sim.block(vec![unbond], vec![]);
    sim.settle(0);
    assert_eq!(sim.worker(1).unbonding, MIN_WORKER_BOND, "not released yet");

    // Into the global challenge window of epoch 1.
    sim.now = sim
        .now
        .max(sim.current().start_timestamp + EPOCH_SECONDS / 2);
    let challenge = sim.challenge("bad");
    sim.block(vec![challenge], vec![]);
    assert_eq!(sim.worker(1).unbonding, MIN_WORKER_BOND * 9 / 10);

    sim.wait_until_closable();
    let close = sim.close(1);
    sim.block(vec![close], vec![]);
    sim.settle(1);
    assert_eq!(sim.worker(1).unbonding, 0, "released with its own epoch");
    assert_eq!(sim.status("bad").as_deref(), Some("refunded"));
}

/// Bond that began to unbond before the close leaves with that epoch, and only that part.
#[test]
fn each_part_of_a_bond_is_released_with_the_epoch_it_was_unbonded_in() {
    let mut sim = Sim::new(1);
    let part = MIN_WORKER_BOND / 4;
    let (first, job) = (sim.unbond(1, part), sim.escrow("job", 0));
    let receipt = sim.receipt("job", 0, sim.now);
    sim.block(vec![first, job], vec![receipt]);
    sim.wait_until_closable();
    let (close, second) = (sim.close(0), sim.unbond(1, 2 * part));
    sim.block(vec![close, second], vec![]);
    sim.settle(0);
    assert_eq!(sim.worker(1).unbonding, 2 * part);
    sim.wait_until_closable();
    let close = sim.close(1);
    sim.block(vec![close], vec![]);
    sim.settle(1);
    assert_eq!(sim.worker(1).unbonding, 0);
}

/// Leaving during the settlement does not forfeit the reward the closed epoch already earned.
#[test]
fn unbonding_during_a_settlement_keeps_the_closed_epochs_reward() {
    let mut sim = closing(slow());
    let unbond = sim.unbond(0, MIN_WORKER_BOND);
    sim.block(vec![unbond], vec![]);
    assert!(!sim.worker(0).active);
    sim.settle(0);
    assert_eq!(sim.worker(0).rewards_accumulated, COMPUTE_POOL);
}

/// Leaving in the very block that closes the epoch is leaving in the new epoch.
#[test]
fn unbonding_in_the_closing_block_keeps_the_closed_epochs_reward() {
    for limit in [1, 10_000] {
        let mut sim = Sim::new(limit);
        let escrow = sim.escrow("job", 0);
        let receipt = sim.receipt("job", 0, sim.now);
        sim.block(vec![escrow], vec![receipt]);
        sim.wait_until_closable();
        let (close, unbond) = (sim.close(0), sim.unbond(0, MIN_WORKER_BOND));
        sim.block(vec![close, unbond], vec![]);
        assert!(!sim.worker(0).active);
        sim.settle(0);
        let earned = sim.worker(0).rewards_accumulated;
        assert_eq!(earned, COMPUTE_POOL, "limit {limit}");
    }
}

/// The new epoch's challenge window does not reopen the closed epoch's jobs, even while their
/// records still wait for the settlement.
#[test]
fn a_job_of_the_closed_epoch_cannot_be_challenged_in_the_next_window() {
    let mut sim = closing(slow_with_global_windows());
    let last = format!("old-{}", FILLER - 1);
    sim.now = sim.current().start_timestamp + EPOCH_SECONDS / 2;
    let late = sim.challenge(&last);
    assert!(!sim.try_block(vec![late.clone()], vec![]));
    sim.undo_nonce(&late);
    sim.settle(0);
    assert_eq!(sim.status(&last).as_deref(), Some("settled"));
    assert_eq!(sim.worker(0).rewards_accumulated, COMPUTE_POOL);
}

#[test]
fn an_epoch_cannot_close_twice_or_while_the_previous_one_settles() {
    let mut sim = closing(slow());
    let again = sim.close(0);
    assert!(!sim.try_block(vec![again.clone()], vec![]));
    sim.undo_nonce(&again);
    // Long after epoch 1 could close by time alone.
    sim.now += 2 * EPOCH_SECONDS;
    let next = sim.close(1);
    assert!(!sim.try_block(vec![next.clone()], vec![]));
    sim.undo_nonce(&next);
    sim.settle(0);
    let next = sim.close(1);
    sim.block(vec![next], vec![]);
    assert_eq!(sim.current().epoch_id, 2);
}

/// A closed epoch takes no more receipts, whether or not its walk has reached the escrow.
#[test]
fn receipts_for_escrows_of_the_closed_epoch_are_refused() {
    for budget in [1, 10_000] {
        let mut sim = Sim::new(budget);
        let mut escrows: Vec<_> = (0..3).map(|i| sim.escrow(&format!("f-{i}"), 0)).collect();
        escrows.push(sim.escrow("unused", 0));
        sim.block(escrows, vec![]);
        sim.wait_until_closable();
        let before = sim.balance(&sim.client.address());
        let close = sim.close(0);
        sim.block(vec![close], vec![]);
        for epoch_id in [0, 1] {
            let receipt = sim.receipt_for_epoch("unused", 0, sim.now, epoch_id);
            assert!(!sim.try_block(vec![], vec![receipt]), "budget {budget}");
        }
        sim.settle(0);
        assert_eq!(sim.balance(&sim.client.address()), before + 4 * PREPAY);
    }
}

/// The settlement limit changes when records settle, never what they settle to.
#[test]
fn the_outcome_does_not_depend_on_the_settlement_limit() {
    let outcome = |budget: u64| {
        let mut sim = Sim::new(budget);
        let escrows = (0..9)
            .map(|i| sim.escrow(&format!("j-{i}"), i % 2))
            .collect();
        let receipts = (0..7)
            .map(|i| sim.receipt(&format!("j-{i}"), i % 2, sim.now))
            .collect();
        sim.block(escrows, receipts);
        let (challenge, unbond) = (sim.challenge("j-3"), sim.unbond(0, 7));
        sim.block(vec![challenge, unbond], vec![]);
        sim.wait_until_closable();
        let close = sim.close(0);
        sim.block(vec![close], vec![]);
        sim.settle(0);
        let holders = [&sim.client, &sim.owners[0], &sim.owners[1]];
        let balances = holders.map(|key| sim.balance(&key.address()));
        let paid = sim.epoch(0).total_tokens;
        (balances, paid, sim.current().reward_budget, sim.minted())
    };
    let expected = outcome(1);
    // Worker 1 is penalized, so only worker 0's four jobs count.
    assert_eq!(expected.1, 4 * TOKENS);
    for budget in [2, 3, 10_000] {
        assert_eq!(outcome(budget), expected, "budget {budget}");
    }
}

/// M1: a penalty counts for the epoch of the fault. One in the new epoch neither lifts nor
/// replaces one in the epoch that is settling.
#[test]
fn penalties_in_two_unfinished_epochs_both_hold() {
    let mut sim = Sim::with_params(slow_with_global_windows());
    let mut escrows: Vec<_> = (0..FILLER)
        .map(|i| sim.escrow(&format!("old-{i}"), i % 2))
        .collect();
    // A second bond keeps both workers active when they are slashed.
    escrows.extend([sim.register(0), sim.register(1), sim.slash(0)]);
    let receipts = (0..FILLER)
        .map(|i| sim.receipt(&format!("old-{i}"), i % 2, sim.now))
        .collect();
    sim.block(escrows, receipts);
    sim.wait_until_closable();
    let close = sim.close(0);
    sim.block(vec![close], vec![]);

    // Epoch 1, while epoch 0 settles: worker 0 is slashed again, worker 1 for the first time.
    let jobs = vec![sim.escrow("a", 0), sim.escrow("b", 1)];
    let receipts = (0..2)
        .map(|i| sim.receipt(["a", "b"][i], i, sim.now))
        .collect();
    sim.block(jobs, receipts);
    let slashes = vec![sim.slash(0), sim.slash(1)];
    sim.block(slashes, vec![]);
    assert_eq!(sim.epoch(0).status, EpochStatus::Closing);
    sim.settle(0);
    assert_eq!(sim.worker(0).rewards_accumulated, 0, "penalized in epoch 0");
    assert_eq!(sim.worker(1).rewards_accumulated, COMPUTE_POOL);

    sim.wait_until_closable();
    let close = sim.close(1);
    sim.block(vec![close], vec![]);
    sim.settle(1);
    assert_eq!(sim.epoch(1).total_tokens, 0, "both penalized in epoch 1");
    assert_eq!(sim.minted(), COMPUTE_POOL);
}

/// M3: each task, each worker with a settled task and each worker that began to unbond is one
/// record, so this many blocks settle an epoch, whatever became of its tasks.
#[test]
fn a_settlement_takes_as_many_blocks_as_its_records_need() {
    const TASKS: usize = 9;
    for limit in [1, 2, 4, 100] {
        let mut sim = Sim::new(limit);
        let mut transactions: Vec<_> = (0..TASKS)
            .map(|i| sim.escrow(&format!("t-{i}"), i % 2))
            .collect();
        transactions.extend([sim.register(0), sim.unbond(0, 5)]);
        // Two tasks never get a receipt and one of the others is challenged.
        let receipts = (0..TASKS - 2)
            .map(|i| sim.receipt(&format!("t-{i}"), i % 2, sim.now))
            .collect();
        sim.block(transactions, receipts);
        let challenge = sim.challenge("t-0");
        sim.block(vec![challenge], vec![]);
        sim.wait_until_closable();
        let close = sim.close(0);
        sim.block(vec![close], vec![]);
        let (workers, unbonds) = (2, 1);
        let records = TASKS as u64 + workers + unbonds;
        assert_eq!(1 + sim.settle(0), records.div_ceil(limit), "limit {limit}");
        assert_eq!(sim.epoch(0).close_cursor, records);
    }
}

/// Of a settled epoch the state keeps the task statuses and the workers' rewards, but no job, escrow
/// or index entry (L1).
#[test]
fn a_settlement_leaves_no_task_records_behind() {
    for limit in [1, 10_000] {
        let mut sim = Sim::new(limit);
        let before = sim.keys();
        let escrows = (0..4).map(|i| sim.escrow(&format!("t-{i}"), 0)).collect();
        let receipts = (0..3)
            .map(|i| sim.receipt(&format!("t-{i}"), 0, sim.now))
            .collect();
        sim.block(escrows, receipts);
        sim.wait_until_closable();
        let close = sim.close(0);
        sim.block(vec![close], vec![]);
        sim.settle(0);
        let keys = sim.keys();
        // Accounts and public keys belong to their owners, not to the tasks.
        let added: Vec<Vec<u8>> = keys
            .difference(&before)
            .filter(|key| !key.starts_with(b"acc:") && !key.starts_with(b"pk:"))
            .cloned()
            .collect();
        let workers = MirasetApp::epoch_workers_key(0);
        let mut expected = vec![
            MirasetApp::emission_key(),
            MirasetApp::epoch_key(1),
            MirasetApp::index_entry_key(&workers, 0),
            workers,
            MirasetApp::task_key("t-0"),
            MirasetApp::task_key("t-1"),
            MirasetApp::task_key("t-2"),
        ];
        expected.sort();
        assert_eq!(added, expected, "limit {limit}");
    }
}

/// A settlement step changes only the workers of its records, however many are registered.
#[test]
fn a_settlement_step_does_not_depend_on_the_number_of_workers() {
    let mut sim = Sim::new(1);
    let unbonds = vec![sim.unbond(0, 1), sim.unbond(1, 1)];
    sim.block(unbonds, vec![]);
    sim.wait_until_closable();
    let close = sim.close(0);
    sim.block(vec![close], vec![]);
    assert_eq!((sim.worker(0).unbonding, sim.worker(1).unbonding), (0, 1));
    sim.block(vec![], vec![]);
    assert_eq!((sim.worker(0).unbonding, sim.worker(1).unbonding), (0, 0));
    assert_eq!(sim.epoch(0).status, EpochStatus::Finalized);
}

/// L3: damaged records are counted and left alone; every other record of the epoch settles and
/// the chain goes on.
#[test]
fn a_damaged_record_does_not_stop_the_settlement() {
    for limit in [1, 10_000] {
        let mut sim = Sim::new(limit);
        let escrows = (0..4).map(|i| sim.escrow(&format!("t-{i}"), 0)).collect();
        let receipts = (0..4)
            .map(|i| sim.receipt(&format!("t-{i}"), 0, sim.now))
            .collect();
        sim.block(escrows, receipts);
        let tasks = MirasetApp::epoch_escrows_key(0);
        sim.overwrite(&MirasetApp::index_entry_key(&tasks, 0), None);
        sim.overwrite(&MirasetApp::job_key("t-1"), Some(b"{"));
        sim.wait_until_closable();
        let close = sim.close(0);
        sim.block(vec![close], vec![]);
        sim.settle(0);
        assert_eq!(sim.epoch(0).unsettled_records, 2, "limit {limit}");
        assert_eq!(sim.epoch(0).total_tokens, 2 * TOKENS);
        assert_eq!(sim.status("t-0").as_deref(), Some("submitted"));
        assert_eq!(sim.status("t-3").as_deref(), Some("settled"));
        assert_eq!(sim.worker(0).rewards_accumulated, COMPUTE_POOL);
    }
}

/// The shares are the ones of the reference formula, up to the base unit rounding moves, and
/// add up to the same pool.
#[test]
fn rewards_match_the_reference_distribution() {
    const TASKS: usize = 7;
    let mut sim = Sim::new(2);
    // Two tasks for worker 0 and five for worker 1: neither share is whole.
    let worker = |i: usize| usize::from(i >= 2);
    let escrows = (0..TASKS)
        .map(|i| sim.escrow(&format!("t-{i}"), worker(i)))
        .collect();
    let receipts = (0..TASKS)
        .map(|i| sim.receipt(&format!("t-{i}"), worker(i), sim.now))
        .collect();
    sim.block(escrows, receipts);
    sim.wait_until_closable();
    let close = sim.close(0);
    sim.block(vec![close], vec![]);
    sim.settle(0);

    let workers = [(0, 2 * TOKENS), (1, 5 * TOKENS)].map(|(index, tokens)| WorkerInfo {
        epoch_tokens: tokens,
        active: true,
        ..sim.worker(index)
    });
    let expected = crate::core::types::EpochRewardConfig::default().distribute(BUDGET, &workers);
    let stored = sim.epoch(0).distribution.unwrap();
    assert_eq!(
        (
            stored.compute_pool,
            stored.capacity_pool,
            stored.undistributed
        ),
        (
            expected.compute_pool,
            expected.capacity_pool,
            expected.undistributed
        )
    );
    for (index, worker) in workers.iter().enumerate() {
        let paid = sim.worker(index).rewards_accumulated;
        let reference = expected.worker_rewards[&worker.worker_id];
        assert!(paid.abs_diff(reference) <= 1, "{paid} vs {reference}");
    }
    assert_eq!(sim.minted(), COMPUTE_POOL);
}

/// One task of `worker-0` in the current epoch, then close and settle the epoch.
fn run_epoch_with_one_task(sim: &mut Sim) {
    let epoch_id = sim.current().epoch_id;
    let job = format!("task-of-{epoch_id}");
    let escrow = sim.escrow(&job, 0);
    let receipt = sim.receipt(&job, 0, sim.now);
    sim.block(vec![escrow], vec![receipt]);
    sim.wait_until_closable();
    let close = sim.close(epoch_id);
    sim.block(vec![close], vec![]);
    sim.settle(epoch_id);
}

/// The budget, with what earlier epochs left unpaid, never exceeds what may still be minted.
#[test]
fn the_budget_and_its_carry_over_shrink_to_what_is_left_of_the_emission() {
    for limit in [1, 10_000] {
        let mut sim = Sim::new(limit);
        let left = 2 * BUDGET;
        sim.set_emission(MAX_EMISSION - left);
        run_epoch_with_one_task(&mut sim);
        // 600 minted, 1 400 left: the full 1 000 + 400 still fits exactly.
        assert_eq!(sim.current().reward_budget, left - COMPUTE_POOL);
        run_epoch_with_one_task(&mut sim);
        // 840 more: 560 left, less than one fresh budget plus the 560 carried over.
        let left = left - COMPUTE_POOL - 840;
        assert_eq!(sim.emission(), MAX_EMISSION - left);
        assert_eq!(sim.current().reward_budget, left);
        assert_eq!(sim.epoch(1).emission_total, MAX_EMISSION - left);
        for _ in 0..12 {
            run_epoch_with_one_task(&mut sim);
            assert!(sim.current().reward_budget <= MAX_EMISSION - sim.emission());
        }
        assert!(MAX_EMISSION - sim.emission() <= 1);
    }
}

/// The cap holds where rewards are paid, whatever budget the epoch has.
#[test]
fn no_reward_is_minted_past_the_emission_cap() {
    let mut sim = Sim::new(10_000);
    sim.set_emission(MAX_EMISSION - 100);
    assert_eq!(sim.current().reward_budget, BUDGET);
    run_epoch_with_one_task(&mut sim);
    assert_eq!((sim.emission(), sim.minted()), (MAX_EMISSION, 100));
    // Work is still paid for by its clients when nothing is left to mint.
    let owner = sim.owners[0].address();
    let before = sim.balance(&owner);
    run_epoch_with_one_task(&mut sim);
    assert_eq!(sim.balance(&owner), before + COST);
    assert_eq!(
        (sim.emission(), sim.current().reward_budget),
        (MAX_EMISSION, 0)
    );
}
