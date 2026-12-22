//! Rules for work, challenges and bonds around an epoch close.

mod sim;

use super::*;
use crate::core::types::{EpochStatus, MIN_WORKER_BOND};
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
