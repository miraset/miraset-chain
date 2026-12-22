//! Closing an epoch (docs/adr/proposal-bounded-epoch-finalization.md).
//!
//! The close transaction opens the next epoch at once and leaves the old one `Closing`. Every
//! block then settles at most `close_records_per_block` of its records, after the block's own
//! payload, until it is `Finalized`. Work, challenges, bonds and penalties always belong to the
//! current epoch, so nothing a block carries can change what is being settled:
//!
//! - an epoch closes only after every challenge window in it is over, so its jobs are final;
//! - a receipt needs an escrow locked in the current epoch, so its escrows are final too;
//! - bond unbonded in the new epoch waits for the new epoch's settlement;
//! - the next close waits for this settlement, so at most two epochs are unfinished.

use super::MirasetApp;
use super::execution::{BlockExecution, Tree};
use crate::core::types::{
    EpochInfo, EpochRewardConfig, EpochRewardDistribution, EpochStatus, EscrowStatus, JobEscrow,
    MAX_EMISSION, PendingJob, Transaction,
};
use hotstuff_rs::block_tree::pluggables::KVStore;

impl BlockExecution {
    /// `system:epoch_manager`: close the current epoch and open the next one.
    pub(super) fn apply_epoch_close<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        tx: &Transaction,
    ) -> Option<()> {
        // Only a genesis governance key may close an epoch: closing mints the epoch's reward
        // budget (TODO 8.5.1; before this anyone could mint by repeating rollovers).
        if !self.params.is_governance(&tx.sender) || tx.amount != 0 {
            return None;
        }
        let epoch_bytes: [u8; 8] = tx.payload.as_slice().try_into().ok()?;
        if u64::from_be_bytes(epoch_bytes) != self.current_epoch.epoch_id
            || self.closing_epoch.is_some()
        {
            return None;
        }
        // At most one epoch per `epoch_seconds` of block time (ADR-0004 monthly emission),
        // and not before every submitted receipt has left its challenge window (SOW §8).
        let now_secs = self.block_time_ms / 1000;
        if now_secs < self.current_epoch.closable_at(self.params.epoch_seconds)? {
            return None;
        }
        // The next epoch starts with a fresh budget; what this one leaves unpaid is added when
        // it has settled (`finalize_epoch`), which is before the next one can close.
        let next = EpochInfo::new(
            self.current_epoch.epoch_id.checked_add(1)?,
            now_secs,
            self.params.epoch_reward_budget.min(self.unminted(tree)),
        );
        let mut closing = std::mem::replace(&mut self.current_epoch, next);
        closing.status = EpochStatus::Closing;
        self.closing_epoch = Some(closing);
        self.closing_modified = true;
        self.epoch_modified = true;
        Some(())
    }

    /// Settle the closing epoch's next records, at most `close_records_per_block` (owner decision
    /// 2026-12-22). Every block calls this after its payload, including empty blocks; the block
    /// that settles the last record finalizes the epoch.
    ///
    /// The records are the epoch's tasks, then the workers those tasks belong to, then the
    /// workers whose bond waited for the epoch, so an epoch settles in
    /// `⌈(tasks + workers + unbonding workers) / close_records_per_block⌉` blocks. Each step
    /// changes a few entries, and no step depends on how many workers are registered.
    ///
    /// A record that cannot settle is left as it is and counted. Refusing the block instead would
    /// stop the chain, since every following block would meet the same record.
    pub(super) fn advance_epoch_close<K: KVStore>(&mut self, tree: &Tree<'_, '_, K>) -> Option<()> {
        let Some(mut epoch) = self.closing_epoch.take() else {
            return Some(());
        };
        let index = EpochIndexes::of(epoch.epoch_id);
        let tasks = self.stored_u64(tree, &index.tasks);
        let unbonds = self.stored_u64(tree, &index.unbonds);
        for _ in 0..self.params.close_records_per_block {
            let cursor = epoch.close_cursor;
            let settled = if let Some(seq) = position_in(cursor, 0, tasks) {
                self.settle_task(tree, &index, seq, &mut epoch)
            } else {
                // The settled tasks above filled this index; it is complete now.
                let workers = self.stored_u64(tree, &index.workers);
                if let Some(seq) = position_in(cursor, tasks, workers) {
                    self.reward_worker(tree, &index, seq, &mut epoch)
                } else if let Some(seq) =
                    position_in(cursor, tasks.saturating_add(workers), unbonds)
                {
                    self.release_bond(tree, &index, seq, epoch.epoch_id)
                } else {
                    break;
                }
            };
            if settled.is_none() {
                epoch.unsettled_records = epoch.unsettled_records.saturating_add(1);
            }
            epoch.close_cursor = cursor.saturating_add(1);
        }
        let workers = self.stored_u64(tree, &index.workers);
        let records = tasks.saturating_add(workers).saturating_add(unbonds);
        if epoch.close_cursor >= records {
            self.finalize_epoch(tree, &index, &mut epoch)?;
        }
        self.closing_epoch = Some(epoch);
        self.closing_modified = true;
        Some(())
    }

    /// What [`MAX_EMISSION`] still allows to be minted.
    fn unminted<K: KVStore>(&self, tree: &Tree<'_, '_, K>) -> u64 {
        let minted = self.stored_u64(tree, &MirasetApp::emission_key());
        MAX_EMISSION.saturating_sub(minted)
    }

    /// Record what the epoch paid and pass its unpaid budget to the current epoch, as far as the
    /// emission cap allows.
    fn finalize_epoch<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        index: &EpochIndexes,
        epoch: &mut EpochInfo,
    ) -> Option<()> {
        let (compute_pool, capacity_pool) = reward_pools(epoch)?;
        // Nothing pays the capacity pool, so all of it is in here: it is paused (owner decision
        // 2026-12-22, vault ADR-0025), since self-reported uptime and VRAM must not earn rewards
        // until the benchmark and test tasks exist. Where it goes instead is open; it now rolls
        // over with the rest (REWARDS §5.2-5.3), and this is the place to change that.
        let undistributed = epoch.reward_budget.checked_sub(epoch.rewards_paid)?;
        self.current_epoch.reward_budget = self
            .current_epoch
            .reward_budget
            .checked_add(undistributed)?
            .min(self.unminted(tree));
        self.epoch_modified = true;
        epoch.emission_total = self.stored_u64(tree, &MirasetApp::emission_key());
        epoch.status = EpochStatus::Finalized;
        epoch.distribution = Some(EpochRewardDistribution {
            total_reward: epoch.reward_budget,
            compute_pool,
            capacity_pool,
            worker_rewards: std::collections::BTreeMap::new(),
            undistributed,
        });
        self.delete(index.tasks.clone());
        self.delete(index.unbonds.clone());
        Some(())
    }

    /// Bring one task to its final state and delete its records. The task status stays: it is
    /// the permanent on-chain record (owner decision 2026-12-22) and refuses a replay.
    fn settle_task<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        index: &EpochIndexes,
        seq: u64,
        epoch: &mut EpochInfo,
    ) -> Option<()> {
        let id = String::from_utf8(self.index_entry(tree, &index.tasks, seq)?).ok()?;
        let escrow = self.escrow(tree, &id)?;
        match escrow.status {
            // Never got a receipt: the prepay returns (REWARDS §6 value conservation).
            EscrowStatus::Open => self.credit_all(tree, &[(&escrow.client, escrow.amount)])?,
            EscrowStatus::Reserved => self.settle_job(tree, &id, &escrow, epoch)?,
            // Cancelled by its client, who has the prepay back.
            EscrowStatus::Refunded | EscrowStatus::Settled => {}
        }
        self.delete(MirasetApp::index_entry_key(&index.tasks, seq));
        self.local_escrows.remove(&id);
        self.delete(MirasetApp::escrow_key(&id));
        if escrow.status == EscrowStatus::Reserved {
            self.local_jobs.remove(&id);
            self.delete(MirasetApp::job_key(&id));
        }
        Some(())
    }

    /// Pay an unchallenged job from its escrow and refund the rest; refund a challenged job in
    /// full. Tokens are counted only here (REWARDS §3.3), so a challenge still excludes them.
    fn settle_job<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        task_id: &str,
        escrow: &JobEscrow,
        epoch: &mut EpochInfo,
    ) -> Option<()> {
        let job = self.job(tree, task_id)?;
        let status = if job.challenged {
            self.credit_all(tree, &[(&job.client, escrow.amount)])?;
            "refunded"
        } else {
            let refund = escrow.amount.checked_sub(job.cost)?;
            let total_tokens = epoch.total_tokens.checked_add(job.tokens)?;
            self.credit_all(tree, &[(&job.owner, job.cost), (&job.client, refund)])?;
            self.count_tokens(tree, &job, epoch, total_tokens);
            "settled"
        };
        self.put(MirasetApp::task_key(task_id), status.as_bytes().to_vec());
        Some(())
    }

    /// Count a paid job for its worker, and for the worker's compute score unless a penalty or
    /// leaving before the epoch closed forfeited it. `total_tokens` is the epoch's new total,
    /// which bounds every other count here.
    fn count_tokens<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        job: &PendingJob,
        epoch: &mut EpochInfo,
        total_tokens: u64,
    ) {
        let Some(mut worker) = self.worker(tree, &job.worker_id) else {
            return;
        };
        let epoch_id = epoch.epoch_id;
        if worker.settled_epoch != Some(epoch_id) {
            worker.settled_epoch = Some(epoch_id);
            worker.epoch_tokens = 0;
            let entry = MirasetApp::worker_reward_entry(&job.worker_id, 0);
            // `None` only past 2^64 entries.
            let _ = self.push_index(tree, &MirasetApp::epoch_workers_key(epoch_id), entry);
        }
        if !worker.is_penalized_in(epoch_id) {
            epoch.total_tokens = total_tokens;
            if worker.active_at_end_of(epoch_id) {
                worker.epoch_tokens = worker.epoch_tokens.saturating_add(job.tokens);
                epoch.eligible_tokens = epoch.eligible_tokens.saturating_add(job.tokens);
            }
        }
        worker.completed_tasks = worker.completed_tasks.saturating_add(1);
        self.local_workers.insert(job.worker_id.clone(), worker);
    }

    /// Pay a worker its share of the compute pool, by eligible tokens. Shares are differences of
    /// a running total, so together they are exactly the pool, whatever the rounding. This is the
    /// only place that mints, so the emission cap is enforced here; budgets already respect it.
    fn reward_worker<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        index: &EpochIndexes,
        seq: u64,
        epoch: &mut EpochInfo,
    ) -> Option<()> {
        let entry = self.index_entry(tree, &index.workers, seq)?;
        let (worker_id, _) = MirasetApp::parse_worker_reward(&entry)?;
        let mut worker = self.worker(tree, &worker_id)?;
        let tokens = std::mem::take(&mut worker.epoch_tokens);
        if tokens > 0 {
            let (pool, _) = reward_pools(epoch)?;
            let rewarded = epoch.rewarded_tokens.checked_add(tokens)?;
            let reward = share(pool, rewarded, epoch.eligible_tokens)?.checked_sub(share(
                pool,
                epoch.rewarded_tokens,
                epoch.eligible_tokens,
            )?)?;
            let reward = reward.min(self.unminted(tree));
            let rewards_paid = epoch.rewards_paid.checked_add(reward)?;
            worker.rewards_accumulated = worker.rewards_accumulated.checked_add(reward)?;
            self.credit_all(tree, &[(&worker.owner_address, reward)])?;
            if reward > 0 {
                let minted = self.stored_u64(tree, &MirasetApp::emission_key()) + reward;
                self.put(MirasetApp::emission_key(), minted.to_be_bytes().to_vec());
            }
            epoch.rewarded_tokens = rewarded;
            epoch.rewards_paid = rewards_paid;
            self.put(
                MirasetApp::index_entry_key(&index.workers, seq),
                MirasetApp::worker_reward_entry(&worker_id, reward),
            );
        }
        self.local_workers.insert(worker_id, worker);
        Some(())
    }

    /// Pay a worker's owner the bond that waited for this epoch.
    fn release_bond<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        index: &EpochIndexes,
        seq: u64,
        epoch_id: u64,
    ) -> Option<()> {
        let worker_id = String::from_utf8(self.index_entry(tree, &index.unbonds, seq)?).ok()?;
        let mut worker = self.worker(tree, &worker_id)?;
        let released = worker.release_unbonding(epoch_id);
        self.credit_all(tree, &[(&worker.owner_address, released)])?;
        self.local_workers.insert(worker_id, worker);
        self.delete(MirasetApp::index_entry_key(&index.unbonds, seq));
        Some(())
    }
}

/// Keys of the indexes a settlement walks.
struct EpochIndexes {
    tasks: Vec<u8>,
    workers: Vec<u8>,
    unbonds: Vec<u8>,
}

impl EpochIndexes {
    fn of(epoch_id: u64) -> Self {
        Self {
            tasks: MirasetApp::epoch_escrows_key(epoch_id),
            workers: MirasetApp::epoch_workers_key(epoch_id),
            unbonds: MirasetApp::epoch_unbonds_key(epoch_id),
        }
    }
}

/// `cursor`'s position in the `len` records that begin at `start`, if it is among them.
fn position_in(cursor: u64, start: u64, len: u64) -> Option<u64> {
    cursor.checked_sub(start).filter(|seq| *seq < len)
}

/// The compute and capacity pools of the epoch's budget (REWARDS §2).
fn reward_pools(epoch: &EpochInfo) -> Option<(u64, u64)> {
    EpochRewardConfig::default().split(epoch.reward_budget).ok()
}

/// `pool × part / whole`, rounded down.
fn share(pool: u64, part: u64, whole: u64) -> Option<u64> {
    let product = u128::from(pool).checked_mul(u128::from(part))?;
    u64::try_from(product.checked_div(u128::from(whole))?).ok()
}
