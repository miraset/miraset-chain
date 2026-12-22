//! What a worker's record says about each of the two epochs that can be unfinished at once: the
//! current one, and the one before it while its records settle.
//!
//! Everything a worker does counts for the current epoch. The settlement of the previous epoch
//! must not see it, so the record keeps the older epoch's view of each value that both use. Two
//! views are enough: an epoch cannot close before the previous one has settled.

use crate::core::types::{MIN_WORKER_BOND, WorkerInfo};

impl WorkerInfo {
    /// Set whether the worker is bonded, keeping what it was before `current_epoch`.
    pub(crate) fn set_active(&mut self, active: bool, current_epoch: u64) {
        if self.active == active {
            return;
        }
        if self.active_changed_epoch < current_epoch {
            self.active_before_change = self.active;
            self.active_changed_epoch = current_epoch;
        }
        self.active = active;
    }

    /// Whether the worker was bonded when `epoch_id`, the current or the previous epoch, ended
    /// (now, if it has not). Only such workers share its compute pool.
    pub(crate) fn active_at_end_of(&self, epoch_id: u64) -> bool {
        if self.active_changed_epoch > epoch_id {
            self.active_before_change
        } else {
            self.active
        }
    }

    /// Zero the worker's compute score for `current_epoch`.
    pub(crate) fn mark_penalized(&mut self, current_epoch: u64) {
        if self.penalty_marked && self.penalized_epoch != current_epoch {
            self.previous_penalized_epoch = Some(self.penalized_epoch);
        }
        self.penalty_marked = true;
        self.penalized_epoch = current_epoch;
    }

    /// Whether a penalty zeroed the compute score for `epoch_id`, the current or the previous
    /// epoch.
    pub(crate) fn is_penalized_in(&self, epoch_id: u64) -> bool {
        (self.penalty_marked && self.penalized_epoch == epoch_id)
            || self.previous_penalized_epoch == Some(epoch_id)
    }

    /// Move `amount` of the stake to the unbonding bond. It stays slashable until `current_epoch`
    /// has settled: until then a challenge can still prove a fault in work it backed. Returns
    /// whether this is the first bond to wait for that settlement; `None` changes nothing.
    pub(crate) fn begin_unbonding(&mut self, amount: u64, current_epoch: u64) -> Option<bool> {
        let stake = self.stake.checked_sub(amount)?;
        let unbonding = self.unbonding.checked_add(amount)?;
        let earlier_this_epoch = if self.unbonding_epoch == current_epoch {
            self.unbonding_latest
        } else {
            0
        };
        self.unbonding_latest = earlier_this_epoch.checked_add(amount)?;
        self.unbonding_epoch = current_epoch;
        self.stake = stake;
        self.unbonding = unbonding;
        self.set_active(self.active && stake >= MIN_WORKER_BOND, current_epoch);
        Some(earlier_this_epoch == 0 && amount > 0)
    }

    /// Take out the bond whose unbonding began in `epoch_id` or before it.
    pub(crate) fn release_unbonding(&mut self, epoch_id: u64) -> u64 {
        let kept = if self.unbonding_epoch > epoch_id {
            self.unbonding_latest.min(self.unbonding)
        } else {
            0
        };
        let released = self.unbonding - kept;
        self.unbonding = kept;
        self.unbonding_latest = kept;
        released
    }

    /// Burn `amount` from the active stake, then from the unbonding bond, oldest part first.
    pub(crate) fn burn_bond(&mut self, amount: u64, current_epoch: u64) {
        let from_stake = amount.min(self.stake);
        self.stake -= from_stake;
        self.unbonding -= (amount - from_stake).min(self.unbonding);
        self.unbonding_latest = self.unbonding_latest.min(self.unbonding);
        self.set_active(self.active && self.stake >= MIN_WORKER_BOND, current_epoch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker(stake: u64) -> WorkerInfo {
        WorkerInfo {
            stake,
            active: true,
            ..WorkerInfo::default()
        }
    }

    #[test]
    fn a_change_in_the_current_epoch_does_not_reach_back() {
        let mut worker = worker(MIN_WORKER_BOND);
        worker.set_active(false, 5);
        assert!(worker.active_at_end_of(4) && !worker.active_at_end_of(5));
        // Bonded again in the same epoch: the end of epoch 4 is still what it was.
        worker.set_active(true, 5);
        worker.set_active(false, 5);
        assert!(worker.active_at_end_of(4) && !worker.active_at_end_of(5));
        worker.set_active(true, 6);
        assert!(!worker.active_at_end_of(5) && worker.active_at_end_of(6));
    }

    #[test]
    fn a_burn_takes_stake_then_the_oldest_unbonding_part() {
        let mut worker = worker(MIN_WORKER_BOND + 30);
        assert_eq!(worker.begin_unbonding(4, 0), Some(true));
        assert_eq!(worker.begin_unbonding(6, 0), Some(false));
        assert_eq!(worker.begin_unbonding(0, 1), Some(false));
        assert_eq!(worker.begin_unbonding(20, 1), Some(true));
        worker.burn_bond(MIN_WORKER_BOND + 5, 1);
        assert_eq!((worker.stake, worker.unbonding), (0, 25));
        assert!(!worker.active);
        assert_eq!(worker.release_unbonding(0), 5);
        worker.burn_bond(3, 1);
        assert_eq!(worker.release_unbonding(1), 17);
        assert_eq!(worker.unbonding, 0);
    }

    #[test]
    fn a_penalty_holds_for_its_epoch_only() {
        let mut worker = worker(MIN_WORKER_BOND);
        assert!(!worker.is_penalized_in(0));
        for epoch in [0, 1, 1, 3] {
            worker.mark_penalized(epoch);
        }
        assert!(worker.is_penalized_in(3) && worker.is_penalized_in(1));
        assert!(!worker.is_penalized_in(2) && !worker.is_penalized_in(4));
    }

    #[test]
    fn unbonding_more_than_the_stake_changes_nothing() {
        let mut worker = worker(MIN_WORKER_BOND);
        let before = worker.clone();
        assert_eq!(worker.begin_unbonding(MIN_WORKER_BOND + 1, 3), None);
        assert_eq!(worker, before);
    }
}
