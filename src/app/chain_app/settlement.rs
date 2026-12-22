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
    EpochInfo, EpochRewardConfig, EpochStatus, EscrowStatus, PendingJob, Transaction, WorkerInfo,
};
use hotstuff_rs::block_tree::pluggables::KVStore;

impl BlockExecution {
    /// `system:epoch_manager`: close the current epoch and open the next one.
    pub(super) fn apply_epoch_close(&mut self, tx: &Transaction) -> Option<()> {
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
            self.params.epoch_reward_budget,
        );
        let mut closing = std::mem::replace(&mut self.current_epoch, next);
        closing.status = EpochStatus::Closing;
        self.closing_epoch = Some(closing);
        self.closing_modified = true;
        self.epoch_modified = true;
        Some(())
    }

    /// Settle the closing epoch's next records, jobs first and then escrows, at most
    /// `close_records_per_block` (owner decision 2026-12-22). Every block calls this after its
    /// payload, including empty blocks; the block that reaches the end finalizes the epoch.
    pub(super) fn advance_epoch_close<K: KVStore>(&mut self, tree: &Tree<'_, '_, K>) -> Option<()> {
        let Some(mut epoch) = self.closing_epoch.take() else {
            return Some(());
        };
        let epoch_id = epoch.epoch_id;
        let job_count = self.index_count(tree, MirasetApp::epoch_jobs_key(epoch_id));
        let escrow_count = self.index_count(tree, MirasetApp::epoch_escrows_key(epoch_id));
        let total = job_count.checked_add(escrow_count)?;
        let end = epoch
            .close_cursor
            .saturating_add(self.params.close_records_per_block)
            .min(total);
        while epoch.close_cursor < end {
            let cursor = epoch.close_cursor;
            if cursor < job_count {
                let id = self.index_id(tree, epoch_id, cursor, true)?;
                if self.settle_job(tree, &id, &mut epoch)? {
                    self.delete_settled_records(&id, true, epoch_id, cursor);
                }
            } else {
                let seq = cursor - job_count;
                let id = self.index_id(tree, epoch_id, seq, false)?;
                if self.refund_escrow(tree, &id, epoch_id)? {
                    self.delete_settled_records(&id, false, epoch_id, seq);
                }
            }
            epoch.close_cursor = cursor.checked_add(1)?;
        }
        if epoch.close_cursor >= total {
            self.finalize_epoch(tree, &mut epoch)?;
        }
        self.closing_epoch = Some(epoch);
        self.closing_modified = true;
        Some(())
    }

    /// Pay the epoch's rewards, release the bond that waited for it and pass its unpaid budget
    /// to the current epoch.
    fn finalize_epoch<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        epoch: &mut EpochInfo,
    ) -> Option<()> {
        let epoch_id = epoch.epoch_id;
        let workers = self.all_workers(tree);
        // Capacity scores use signed epoch snapshots, not registration defaults (REWARDS §3).
        // The 40% pool is paused (owner decision 2026-12-22, vault ADR-0025): self-reported
        // uptime and VRAM must not earn capacity rewards until the benchmark and test tasks
        // exist, so `capacity_measured` stays false and the pool rolls over (§5.2).
        let scoring: Vec<WorkerInfo> = workers
            .iter()
            .map(|worker| scoring_worker(worker, epoch_id))
            .collect();
        let distribution = EpochRewardConfig::default()
            .try_distribute(epoch.reward_budget, &scoring)
            .ok()?;

        for mut worker in workers {
            let reward = distribution.worker_rewards.get(&worker.worker_id);
            let reward = reward.copied().unwrap_or(0);
            worker.rewards_accumulated = worker.rewards_accumulated.checked_add(reward)?;
            worker.epoch_tokens = 0;
            worker.capacity_reported &= worker.capacity_epoch > epoch_id;
            worker.penalty_marked &= worker.penalized_epoch > epoch_id;
            let released = worker.release_unbonding(epoch_id);
            self.credit(&worker.owner_address, tree, reward.checked_add(released)?)?;
            self.local_workers.insert(worker.worker_id.clone(), worker);
        }

        // Unpaid budget (no tokens, unmeasured capacity) rolls over (REWARDS §5.2-5.3, MVP).
        self.current_epoch.reward_budget = self
            .current_epoch
            .reward_budget
            .checked_add(distribution.undistributed)?;
        self.epoch_modified = true;
        epoch.status = EpochStatus::Finalized;
        epoch.distribution = Some(distribution);
        Some(())
    }

    /// Every registered worker as this block has left it, by id.
    fn all_workers<K: KVStore>(&self, tree: &Tree<'_, '_, K>) -> Vec<WorkerInfo> {
        let mut workers: std::collections::BTreeMap<String, WorkerInfo> =
            MirasetApp::read_all_registered_workers(tree)
                .into_iter()
                .map(|worker| (worker.worker_id.clone(), worker))
                .collect();
        workers.extend(self.local_workers.clone());
        workers.into_values().collect()
    }

    /// Pay an unchallenged job from its escrow and refund the rest; refund a challenged job in
    /// full. Verified tokens are counted only here (REWARDS §3.3), so a challenge still excludes
    /// them. Returns whether the job reached a final state: the close then deletes the job and
    /// escrow records and keeps only the task status (owner decision 2026-12-22). Records that
    /// do not need settlement are left as they are.
    fn settle_job<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        task_id: &str,
        epoch: &mut EpochInfo,
    ) -> Option<bool> {
        let Some(job) = self.job(tree, task_id) else {
            return Some(false);
        };
        let Some(escrow) = self.escrow(tree, task_id) else {
            return Some(false);
        };
        if job.epoch_id != epoch.epoch_id || escrow.status != EscrowStatus::Reserved {
            return Some(false);
        }
        let status = if job.challenged {
            self.credit(&job.client, tree, escrow.amount)?;
            "refunded"
        } else {
            self.credit(&job.owner, tree, job.cost)?;
            self.credit(&job.client, tree, escrow.amount.checked_sub(job.cost)?)?;
            self.count_tokens(tree, &job, epoch)?;
            "settled"
        };
        self.put(MirasetApp::task_key(task_id), status.as_bytes().to_vec());
        Some(true)
    }

    /// Count a paid job for its worker's compute score, unless a penalty zeroed that score.
    fn count_tokens<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        job: &PendingJob,
        epoch: &mut EpochInfo,
    ) -> Option<()> {
        let Some(mut worker) = self.take_worker(tree, &job.worker_id) else {
            return Some(());
        };
        if !(worker.penalty_marked && worker.penalized_epoch == epoch.epoch_id) {
            worker.epoch_tokens = worker.epoch_tokens.checked_add(job.tokens)?;
            epoch.total_tokens = epoch.total_tokens.checked_add(job.tokens)?;
        }
        worker.completed_tasks = worker.completed_tasks.checked_add(1)?;
        self.local_workers.insert(job.worker_id.clone(), worker);
        Some(())
    }

    /// Return an Open prepay that never received a receipt (REWARDS §6 value conservation).
    /// Returns whether the escrow is final: the close then deletes its record and index entry.
    /// A missing record is final already (the job walk deleted it); a Reserved escrow whose job
    /// is missing is inconsistent and is kept.
    fn refund_escrow<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        job_id: &str,
        epoch_id: u64,
    ) -> Option<bool> {
        let Some(escrow) = self.escrow(tree, job_id) else {
            return Some(true);
        };
        if escrow.epoch_id != epoch_id {
            return Some(false);
        }
        match escrow.status {
            EscrowStatus::Open => {
                self.credit(&escrow.client, tree, escrow.amount)?;
                Some(true)
            }
            EscrowStatus::Settled | EscrowStatus::Refunded => Some(true),
            EscrowStatus::Reserved => Some(false),
        }
    }

    /// Delete the records of a settled job or escrow and its index entry. The task status
    /// written at settlement is the permanent on-chain record (owner decision 2026-12-22), and
    /// it keeps replay protection: a receipt names its epoch and `job_known` reads the status.
    fn delete_settled_records(&mut self, task_id: &str, jobs: bool, epoch_id: u64, seq: u64) {
        let entry_key = if jobs {
            MirasetApp::epoch_job_entry_key(epoch_id, seq)
        } else {
            MirasetApp::epoch_escrow_entry_key(epoch_id, seq)
        };
        self.delete(entry_key);
        self.local_jobs.remove(task_id);
        self.delete(MirasetApp::job_key(task_id));
        self.local_escrows.remove(task_id);
        self.delete(MirasetApp::escrow_key(task_id));
    }
}

/// `worker` as the rewards of `epoch_id` see it. Registration VRAM and the default uptime do not
/// count; a proven dispute zeros the compute score for that epoch (REWARDS §5.2, §8).
fn scoring_worker(worker: &WorkerInfo, epoch_id: u64) -> WorkerInfo {
    let mut scoring = worker.clone();
    scoring.active = worker.active_at_end_of(epoch_id);
    if worker.capacity_reported && worker.capacity_epoch == epoch_id {
        scoring.uptime_bps = worker.measured_uptime_bps;
        scoring.vram_gib = worker.measured_vram_gib;
    } else {
        scoring.uptime_bps = 0;
        scoring.vram_gib = 0;
    }
    if worker.penalty_marked && worker.penalized_epoch == epoch_id {
        scoring.epoch_tokens = 0;
    }
    scoring
}
