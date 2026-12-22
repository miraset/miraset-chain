//! Incremental execution of one block's payload (PRD R04).
//!
//! `BlockExecution` holds the state a block has changed so far. Transactions and then receipts
//! are applied one at a time in payload order, exactly as a full re-execution would, so
//! block production can try each mempool candidate once (on a copy, kept only if it applies)
//! instead of re-executing the whole growing candidate list per candidate.

use super::MirasetApp;
use super::signatures::SignatureCheck;
use crate::core::key_rotation::{is_rotation, rotation_target};
use crate::core::types::{
    AccountState, AllowanceAction, ChallengeAction, ComputeReceipt, EpochInfo, EpochRewardConfig,
    EpochStatus, EscrowCancel, EscrowReserve, EscrowStatus, JobEscrow, MAX_SLASH_HISTORY,
    MAX_SLASH_REASON_BYTES, MIN_WORKER_BOND, NetworkId, PendingJob, ProtocolParams, SlashCause,
    SlashRecord, Transaction, WorkerBondAction, WorkerInfo, challenge_upheld,
    challenge_window_open, compute_state_commitment, receipt_finalize_deadline,
    settlement_windows_are_global, submit_window_open, worker_slash_amount,
};
use crate::crypto::PqPublicKey;
use crate::mempool::SignatureCache;
use hotstuff_rs::block_tree::accessors::app::AppBlockTreeView;
use hotstuff_rs::block_tree::pluggables::KVStore;
use hotstuff_rs::types::update_sets::AppStateUpdates;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

const WORKER_IDS_KEY: &[u8] = b"workers:all_ids";

/// What closing an epoch writes: the task statuses of settled jobs. Kept apart so that trial
/// copies of [`BlockExecution`] share them.
#[derive(Clone, Default)]
pub(super) struct ClosedRecords {
    /// State writes, unless the block's own updates hold the key.
    writes: BTreeMap<Vec<u8>, Vec<u8>>,
}

/// State a block has changed so far. `None` from an `apply_*` method means the item is invalid
/// on top of this state; the execution must then be discarded (use a copy when trying items).
#[derive(Clone)]
pub(super) struct BlockExecution {
    updates: AppStateUpdates,
    /// Records of an epoch closed in this block.
    closed: Arc<ClosedRecords>,
    local_accounts: BTreeMap<String, AccountState>,
    /// Public keys this block registers (address -> key), written once each by `finish`.
    /// Shared, so the per-system-call trial copy of this execution does not copy ~2 KB keys.
    local_keys: BTreeMap<String, Arc<PqPublicKey>>,
    local_workers: BTreeMap<String, WorkerInfo>,
    /// Slash histories changed in this block: worker id -> records, oldest first.
    local_slashes: BTreeMap<String, Vec<SlashRecord>>,
    local_tasks: BTreeSet<String>,
    /// Allowances changed in this block: `(client, coordinator)` -> remaining.
    local_allowances: BTreeMap<(String, String), u64>,
    /// Job escrows changed in this block.
    local_escrows: BTreeMap<String, JobEscrow>,
    /// Submitted jobs changed in this block.
    local_jobs: BTreeMap<String, PendingJob>,
    /// This block's timestamp (Unix ms), set by `set_block_time`.
    block_time_ms: u64,
    worker_ids: Vec<String>,
    worker_ids_modified: bool,
    current_epoch: EpochInfo,
    epoch_modified: bool,
    /// Genesis protocol parameters (coordinators, governance, price, reward budget).
    params: ProtocolParams,
    /// The network transaction and receipt signatures must be made for.
    network: NetworkId,
    /// Which transaction signatures were already verified outside execution.
    signatures: SignatureCheck,
    /// The node's verified-signature cache, for receipts: a receipt verified at admission or in
    /// an earlier execution on this node is not verified again. `None` verifies every receipt.
    receipt_cache: Option<SignatureCache>,
}

type Tree<'a, 'b, K> = AppBlockTreeView<'a, K>;

impl BlockExecution {
    pub(super) fn new<K: KVStore>(tree: &Tree<'_, '_, K>, network: NetworkId) -> Self {
        Self {
            updates: AppStateUpdates::new(),
            closed: Arc::default(),
            local_accounts: BTreeMap::new(),
            local_keys: BTreeMap::new(),
            local_workers: BTreeMap::new(),
            local_slashes: BTreeMap::new(),
            local_tasks: BTreeSet::new(),
            local_allowances: BTreeMap::new(),
            local_escrows: BTreeMap::new(),
            local_jobs: BTreeMap::new(),
            block_time_ms: 0,
            worker_ids: tree
                .app_state(WORKER_IDS_KEY)
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .unwrap_or_default(),
            worker_ids_modified: false,
            current_epoch: MirasetApp::read_current_epoch(tree),
            epoch_modified: false,
            params: MirasetApp::read_protocol_params(tree),
            network,
            signatures: SignatureCheck::Inline,
            receipt_cache: None,
        }
    }

    /// Consult and fill `cache` for receipt signatures (`SignatureCache::verify_receipt`).
    pub(super) fn with_receipt_cache(mut self, cache: SignatureCache) -> Self {
        self.receipt_cache = Some(cache);
        self
    }

    /// Skip the inline signature check for transactions `check` says were verified.
    pub(super) fn with_signatures(mut self, check: SignatureCheck) -> Self {
        self.signatures = check;
        self
    }

    /// The public key registered for `address` on top of this state.
    fn registered_key<K: KVStore>(
        &self,
        tree: &Tree<'_, '_, K>,
        address: &str,
    ) -> Option<PqPublicKey> {
        self.local_keys
            .get(address)
            .map(|key| PqPublicKey::clone(key))
            .or_else(|| MirasetApp::read_public_key(tree, address))
    }

    /// `tx`'s sender after paying for it: protocol minimum fee, signature (unless already
    /// verified), nonce, funds. A transaction without a key needs its sender's key registered by
    /// now, whatever the pre-pass found, so validators and the leader apply one rule.
    ///
    /// A block synced without its witness ([`SignatureCheck::Detached`]) has no signatures to
    /// check and its size without them is not the size that paid the fee: the certificates on
    /// it vouch for both. The key must still be its sender's, since `register_key` stores it.
    fn charged_sender<K: KVStore>(
        &self,
        tree: &Tree<'_, '_, K>,
        tx: &Transaction,
        sender: &AccountState,
    ) -> Option<AccountState> {
        let registered = self.registered_key(tree, &tx.sender);
        if tx.pubkey.is_empty() && registered.is_none() {
            return None;
        }
        if self.signatures.is_detached() {
            tx.signer_key(registered.as_ref()).ok()?;
            return MirasetApp::apply_signed_transaction_to_sender(tx, sender).ok();
        }
        if !tx.pays_protocol_fee(&self.params) {
            return None;
        }
        if self
            .signatures
            .needs_check(tx, self.network, registered.as_ref())
        {
            tx.verify_signature(self.network, registered.as_ref())
                .ok()?;
        }
        MirasetApp::apply_signed_transaction_to_sender(tx, sender).ok()
    }

    /// Register the key `tx` carries for its sender, if the sender has none yet. Call only once
    /// `tx` is known to apply: its signature, and so the key's address, were checked.
    fn register_key<K: KVStore>(&mut self, tree: &Tree<'_, '_, K>, tx: &Transaction) {
        if tx.pubkey.is_empty() || self.registered_key(tree, &tx.sender).is_some() {
            return;
        }
        if let Ok(key) = PqPublicKey::from_hex(&tx.pubkey) {
            self.local_keys.insert(tx.sender.clone(), Arc::new(key));
        }
    }

    fn put(&mut self, key: Vec<u8>, value: Vec<u8>) {
        // An empty value stands for a deletion in the state commitment (see `finish`).
        debug_assert!(!value.is_empty(), "state values are never empty");
        self.updates.insert(key, value);
    }

    #[cfg(test)]
    pub(super) fn closed_records(&self) -> Arc<ClosedRecords> {
        Arc::clone(&self.closed)
    }

    /// [`Self::put`] for a record of the epoch being closed.
    fn put_closed(&mut self, key: Vec<u8>, value: Vec<u8>) {
        if self.updates.get_insert(&key).is_some() {
            self.put(key, value); // changed earlier in this block: replace that value
        } else {
            Arc::make_mut(&mut self.closed).writes.insert(key, value);
        }
    }

    /// Delete `key`. The block's state commitment records it with an empty value; no deleted
    /// kind of entry is ever stored empty.
    fn delete(&mut self, key: Vec<u8>) {
        self.updates.delete(key);
    }

    fn take_account<K: KVStore>(&mut self, tree: &Tree<'_, '_, K>, address: &str) -> AccountState {
        self.local_accounts
            .remove(address)
            .unwrap_or_else(|| MirasetApp::read_account(tree, address))
    }

    /// The account as this block has left it so far, without taking it out of the state.
    fn account<K: KVStore>(&self, tree: &Tree<'_, '_, K>, address: &str) -> AccountState {
        self.local_accounts
            .get(address)
            .cloned()
            .unwrap_or_else(|| MirasetApp::read_account(tree, address))
    }

    /// The account nonce a transaction from `address` must carry next on top of this state.
    pub(super) fn account_nonce<K: KVStore>(&self, tree: &Tree<'_, '_, K>, address: &str) -> u64 {
        self.local_accounts.get(address).map_or_else(
            || MirasetApp::read_account(tree, address).nonce,
            |a| a.nonce,
        )
    }

    /// Record this block's timestamp: strictly after the parent block's (TODO 8.5.1). The
    /// first block also starts epoch 0, which genesis cannot date.
    pub(super) fn set_block_time<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        timestamp_ms: u64,
    ) -> Option<()> {
        let parent_ms = MirasetApp::read_chain_time_ms(tree);
        if timestamp_ms <= parent_ms {
            return None;
        }
        self.block_time_ms = timestamp_ms;
        self.put(
            MirasetApp::chain_time_key(),
            timestamp_ms.to_be_bytes().to_vec(),
        );
        if parent_ms == 0 && self.current_epoch.epoch_id == 0 {
            self.current_epoch.start_timestamp = timestamp_ms / 1000;
            self.epoch_modified = true;
        }
        Some(())
    }

    fn set_allowance(&mut self, client: &str, coordinator: &str, amount: u64) {
        self.local_allowances.insert(
            (client.to_string(), coordinator.to_ascii_lowercase()),
            amount,
        );
    }

    /// `system:allowance`: the sender sets what a coordinator may still charge it.
    fn apply_allowance(&mut self, tx: &Transaction) -> Option<()> {
        if tx.amount != 0 {
            return None;
        }
        let action: AllowanceAction = serde_json::from_slice(&tx.payload).ok()?;
        // Only for genesis coordinators (by exact, lowercase address): anything else would
        // only add state (review M3).
        if !self.params.is_coordinator(&action.coordinator) {
            return None;
        }
        self.set_allowance(&tx.sender, &action.coordinator, action.amount);
        Some(())
    }

    /// `system:rotate_key`: replace the registered key for `tx.sender`. The sender's current
    /// key already authorized the transaction; the new key proved possession in the payload.
    /// Genesis governance and coordinator addresses cannot rotate (vault ADR-0021 item 5).
    fn apply_rotation<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        tx: &Transaction,
    ) -> Option<()> {
        if self.params.is_governance(&tx.sender) || self.params.is_coordinator(&tx.sender) {
            return None;
        }
        let current = self.registered_key(tree, &tx.sender);
        let new_key = rotation_target(tx, self.network, current.as_ref()).ok()?;
        self.local_keys
            .insert(tx.sender.clone(), std::sync::Arc::new(new_key));
        Some(())
    }

    fn take_worker<K: KVStore>(&mut self, tree: &Tree<'_, '_, K>, id: &str) -> Option<WorkerInfo> {
        self.local_workers
            .remove(id)
            .or_else(|| MirasetApp::read_worker(tree, id))
    }

    /// Burn the normative penalty from `worker`, mark its compute score for zeroing in the
    /// current epoch and append the slash to its history. `amount` is `None` when nothing can
    /// be burned; the penalty mark and the record (with amount 0) still apply.
    fn penalize<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        worker: &mut WorkerInfo,
        amount: Option<u64>,
        cause: SlashCause,
    ) {
        let burned = amount.unwrap_or(0);
        if amount.is_some() {
            apply_slash(worker, burned);
        }
        worker.penalty_marked = true;
        worker.penalized_epoch = self.current_epoch.epoch_id;
        let record = SlashRecord {
            epoch_id: self.current_epoch.epoch_id,
            block_time_ms: self.block_time_ms,
            amount: burned,
            stake_after: worker.stake,
            unbonding_after: worker.unbonding,
            cause,
        };
        let history = push_bounded(self.slash_history(tree, &worker.worker_id), record);
        self.local_slashes.insert(worker.worker_id.clone(), history);
    }

    /// History as this block has left it. An entry that does not decode starts a fresh
    /// history: rejecting the slash would make the worker unslashable for good, and every
    /// validator reads the same bytes, so the outcome stays deterministic. The RPC read path
    /// reports such an entry as an error instead of hiding it.
    fn slash_history<K: KVStore>(
        &self,
        tree: &Tree<'_, '_, K>,
        worker_id: &str,
    ) -> Vec<SlashRecord> {
        if let Some(history) = self.local_slashes.get(worker_id) {
            return history.clone();
        }
        tree.app_state(&MirasetApp::slash_history_key(worker_id))
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Apply one transaction: sender signature, nonce and funds, then its effect. After a
    /// failure (`None`) the state may be partly changed; use [`Self::try_transaction`] to try a
    /// candidate.
    pub(super) fn apply_transaction<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        tx: &Transaction,
    ) -> Option<()> {
        if !is_system_call(tx) {
            return self.apply_transfer(tree, tx);
        }
        let sender_acc = self.take_account(tree, &tx.sender);
        // Reject an unsigned/forged sender, a replayed or out-of-order nonce, overflow, or
        // insufficient funds.
        let updated_sender = self.charged_sender(tree, tx, &sender_acc)?;
        self.local_accounts
            .insert(tx.sender.clone(), updated_sender);
        self.register_key(tree, tx);

        match tx.recipient.as_str() {
            "system:allowance" => self.apply_allowance(tx),
            "system:escrow" => self.apply_escrow(tree, tx),
            "system:escrow_cancel" => self.apply_escrow_cancel(tree, tx),
            "system:challenge" => self.apply_challenge(tree, tx),
            "system:worker_registry" => {
                let action: WorkerBondAction = serde_json::from_slice(&tx.payload).ok()?;
                self.apply_worker_action(tree, tx, action)
            }
            "system:epoch_manager" => self.apply_epoch_rollover(tree, tx),
            _ if is_rotation(tx) => self.apply_rotation(tree, tx),
            _ => None,
        }
    }

    /// Apply `tx` if it is valid on top of this state; otherwise leave the state unchanged.
    ///
    /// Transfers check everything before they change anything, so a failed one costs nothing.
    /// System calls are tried on a copy of the block's state so far, which costs time in
    /// proportion to the block; block production bounds how many it tries
    /// (`MAX_SYSTEM_CALLS_PER_BLOCK`).
    pub(super) fn try_transaction<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        tx: &Transaction,
    ) -> bool {
        if !is_system_call(tx) {
            return self.apply_transfer(tree, tx).is_some();
        }
        let mut trial = self.clone();
        if trial.apply_transaction(tree, tx).is_some() {
            *self = trial;
            true
        } else {
            false
        }
    }

    /// A plain transfer; changes nothing unless it applies. A sender paying itself keeps the
    /// amount (only the fee and nonce change), as before this was made all-or-nothing.
    fn apply_transfer<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        tx: &Transaction,
    ) -> Option<()> {
        // Reject an unsigned/forged sender, a replayed or out-of-order nonce, overflow, or
        // insufficient funds.
        let updated_sender = self.charged_sender(tree, tx, &self.account(tree, &tx.sender))?;
        let mut recipient = if tx.recipient == tx.sender {
            updated_sender.clone()
        } else {
            self.account(tree, &tx.recipient)
        };
        recipient.balance = recipient.balance.checked_add(tx.amount)?;
        self.local_accounts
            .insert(tx.sender.clone(), updated_sender);
        self.local_accounts.insert(tx.recipient.clone(), recipient);
        self.register_key(tree, tx);
        Some(())
    }

    fn apply_worker_action<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        tx: &Transaction,
        action: WorkerBondAction,
    ) -> Option<()> {
        match action {
            WorkerBondAction::Register {
                worker_id,
                bond_amount,
                vram_gib,
                endpoint,
            } => {
                if tx.amount != bond_amount {
                    return None;
                }
                let mut worker = self.take_worker(tree, &worker_id).unwrap_or(WorkerInfo {
                    worker_id: worker_id.clone(),
                    stake: 0,
                    completed_tasks: 0,
                    rewards_accumulated: 0,
                    active: true,
                    vram_gib,
                    uptime_bps: 10000,
                    epoch_tokens: 0,
                    owner_address: tx.sender.clone(),
                    endpoint: endpoint.clone(),
                    unbonding: 0,
                    capacity_reported: false,
                    capacity_epoch: 0,
                    measured_uptime_bps: 0,
                    measured_vram_gib: 0,
                    penalty_marked: false,
                    penalized_epoch: 0,
                });
                // If already has an owner, only owner can add bond
                if !worker.owner_address.is_empty() && worker.owner_address != tx.sender {
                    return None;
                }
                worker.owner_address = tx.sender.clone();
                worker.stake = worker.stake.checked_add(bond_amount)?;
                if vram_gib > 0 {
                    worker.vram_gib = vram_gib;
                }
                if !endpoint.is_empty() {
                    worker.endpoint = endpoint;
                }
                worker.active = worker.stake >= MIN_WORKER_BOND;
                self.local_workers.insert(worker_id.clone(), worker);
                self.worker_ids_modified |=
                    MirasetApp::add_worker_id(&mut self.worker_ids, &worker_id);
            }
            WorkerBondAction::Unbond { worker_id, amount } => {
                if tx.amount != 0 {
                    return None; // nothing to pay into an unbond
                }
                let mut worker = self.take_worker(tree, &worker_id)?;
                // Only owner can unbond
                if worker.owner_address != tx.sender {
                    return None;
                }
                // Two steps (TODO 8.5.1): the amount leaves the active stake now but stays
                // slashable until the epoch closes, when it is paid to the owner.
                worker.stake = worker.stake.checked_sub(amount)?;
                worker.unbonding = worker.unbonding.checked_add(amount)?;
                if worker.stake < MIN_WORKER_BOND {
                    worker.active = false;
                }
                self.local_workers.insert(worker_id, worker);
            }
            WorkerBondAction::Slash {
                worker_id,
                slash_amount,
                reason,
            } => {
                // Only a genesis governance key may slash (TODO 8.5.1); before this anyone could
                // burn any worker's bond. The amount is the 10% base, capped by governance,
                // never the caller's number (ADR-0007, SOW §5.3).
                if !self.params.is_governance(&tx.sender)
                    || tx.amount != 0
                    || reason.is_empty()
                    || reason.len() > MAX_SLASH_REASON_BYTES
                {
                    return None;
                }
                let mut worker = self.take_worker(tree, &worker_id)?;
                let amount =
                    worker_slash_amount(worker.stake, worker.unbonding, self.params.max_slash_bps)?;
                if slash_amount != 0 && slash_amount != amount {
                    return None;
                }
                self.penalize(
                    tree,
                    &mut worker,
                    Some(amount),
                    SlashCause::Governance { reason },
                );
                self.local_workers.insert(worker_id, worker);
            }
            WorkerBondAction::ReportCapacity {
                worker_id,
                epoch_id,
                uptime_bps,
                vram_gib,
            } => {
                if tx.amount != 0 || epoch_id != self.current_epoch.epoch_id || uptime_bps > 10_000
                {
                    return None;
                }
                let mut worker = self.take_worker(tree, &worker_id)?;
                if worker.owner_address != tx.sender || !worker.active {
                    return None;
                }
                worker.capacity_reported = true;
                worker.capacity_epoch = epoch_id;
                worker.measured_uptime_bps = uptime_bps;
                worker.measured_vram_gib = vram_gib;
                self.local_workers.insert(worker_id, worker);
            }
        }
        Some(())
    }

    /// Lock `tx.amount` from the client into a job escrow (REWARDS §6). The fee-and-amount
    /// debit already happened in `charged_sender`; this records the lock.
    fn apply_escrow<K: KVStore>(&mut self, tree: &Tree<'_, '_, K>, tx: &Transaction) -> Option<()> {
        if tx.amount == 0 || has_uppercase(&tx.sender) {
            return None;
        }
        let action: EscrowReserve = serde_json::from_slice(&tx.payload).ok()?;
        if action.job_id.is_empty()
            || action.max_tokens == 0
            || action.model_id.is_empty()
            || action.request_hash.is_empty()
            || action.assigned_worker.is_empty()
        {
            return None;
        }
        if self.escrow(tree, &action.job_id).is_some() || self.job_known(tree, &action.job_id) {
            return None;
        }
        let epoch_id = self.admission_epoch_id()?;
        self.push_index(tree, epoch_id, &action.job_id, false)?;
        self.local_escrows.insert(
            action.job_id,
            JobEscrow {
                client: tx.sender.clone(),
                amount: tx.amount,
                max_tokens: action.max_tokens,
                model_id: action.model_id,
                request_hash: action.request_hash,
                assigned_worker: action.assigned_worker,
                status: EscrowStatus::Open,
                epoch_id,
            },
        );
        Some(())
    }

    /// Client recovers an unused Open prepay before a receipt reserves it.
    fn apply_escrow_cancel<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        tx: &Transaction,
    ) -> Option<()> {
        if tx.amount != 0 {
            return None;
        }
        let action: EscrowCancel = serde_json::from_slice(&tx.payload).ok()?;
        if action.job_id.is_empty() {
            return None;
        }
        let mut escrow = self.escrow(tree, &action.job_id)?;
        if escrow.status != EscrowStatus::Open || escrow.client != tx.sender {
            return None;
        }
        self.credit(&escrow.client, tree, escrow.amount)?;
        escrow.status = EscrowStatus::Refunded;
        self.local_escrows.insert(action.job_id, escrow);
        Some(())
    }

    /// Uphold a challenge when the stated fault is true (SOW §8.3). Payment has not moved yet.
    fn apply_challenge<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        tx: &Transaction,
    ) -> Option<()> {
        if tx.amount != 0 {
            return None;
        }
        let action: ChallengeAction = serde_json::from_slice(&tx.payload).ok()?;
        if action.task_id.is_empty() {
            return None;
        }
        let mut job = self.job(tree, &action.task_id)?;
        // While the epoch is closing, jobs of the next epoch (admitted during the close) can be
        // challenged too; the window check below decides whether their window is open.
        let closing = self.current_epoch.status == EpochStatus::Closing;
        let next_id = self.current_epoch.epoch_id.checked_add(1)?;
        if job.challenged
            || (job.epoch_id != self.current_epoch.epoch_id
                && (!closing || job.epoch_id != next_id))
        {
            return None;
        }
        let now = self.block_time_ms / 1000;
        if !challenge_window_open(
            &self.params,
            self.current_epoch.start_timestamp,
            job.submitted_at,
            now,
        ) {
            return None;
        }
        let escrow = self.escrow(tree, &action.task_id)?;
        if escrow.status != EscrowStatus::Reserved {
            return None;
        }
        let coordinator = self.params.is_coordinator(&tx.sender) && tx.sender == job.coordinator;
        if !challenge_upheld(&job, &escrow, &action.reason, coordinator) {
            return None;
        }
        job.challenged = true;
        if let Some(mut worker) = self.take_worker(tree, &job.worker_id) {
            let amount =
                worker_slash_amount(worker.stake, worker.unbonding, self.params.max_slash_bps);
            let cause = SlashCause::Challenge {
                task_id: job.task_id.clone(),
                reason: action.reason.clone(),
            };
            self.penalize(tree, &mut worker, amount, cause);
            // The job can belong to the next epoch while this one is closing.
            worker.penalized_epoch = job.epoch_id;
            self.local_workers.insert(job.worker_id.clone(), worker);
        }
        self.put(MirasetApp::task_key(&job.task_id), b"challenged".to_vec());
        self.local_jobs.insert(job.task_id.clone(), job);
        Some(())
    }

    /// Epoch rollover and reward distribution (`system:epoch_manager`).
    fn apply_epoch_rollover<K: KVStore>(
        &mut self,
        _tree: &Tree<'_, '_, K>,
        tx: &Transaction,
    ) -> Option<()> {
        // Only a genesis governance key may close an epoch: closing mints the epoch's reward
        // budget (TODO 8.5.1; before this anyone could mint by repeating rollovers). Epoch
        // timing is the governance key's duty until blocks carry a timestamp.
        if !self.params.is_governance(&tx.sender) || tx.amount != 0 {
            return None;
        }
        let epoch_bytes: [u8; 8] = tx.payload.as_slice().try_into().ok()?;
        // At most one epoch per `epoch_seconds` of block time (ADR-0004 monthly emission),
        // and not before every submitted receipt has left its challenge window (SOW §8).
        let now_secs = self.block_time_ms / 1000;
        let earliest = self
            .current_epoch
            .start_timestamp
            .checked_add(self.params.epoch_seconds)?;
        if now_secs < earliest || now_secs < self.current_epoch.pending_finalize_at {
            return None;
        }
        // Target epoch must match current active epoch
        if u64::from_be_bytes(epoch_bytes) != self.current_epoch.epoch_id {
            return None;
        }

        if self.current_epoch.status == EpochStatus::Closing {
            return None; // already closing; the walk runs in every block
        }
        // The close only opens the closing state. Every block after its payload settles up to
        // `close_records_per_block` records (`advance_epoch_close`); the block that settles the
        // last one distributes rewards and opens the next epoch (`finish_epoch_close`).
        self.current_epoch.status = EpochStatus::Closing;
        self.current_epoch.close_cursor = 0;
        self.epoch_modified = true;
        Some(())
    }

    /// Distribute the closing epoch's rewards, finalize it and open the next epoch. Runs in the
    /// block that settles the last record of the close.
    fn finish_epoch_close<K: KVStore>(&mut self, tree: &Tree<'_, '_, K>) -> Option<()> {
        let now_secs = self.block_time_ms / 1000;

        // Load all registered workers from state, augmented by locally updated workers
        let mut all_workers = MirasetApp::read_all_registered_workers(tree);
        for local_w in self.local_workers.values() {
            match all_workers
                .iter()
                .position(|w| w.worker_id == local_w.worker_id)
            {
                Some(pos) => all_workers[pos] = local_w.clone(),
                None => all_workers.push(local_w.clone()),
            }
        }
        all_workers.sort_by(|a, b| a.worker_id.cmp(&b.worker_id));

        // Capacity scores use signed epoch snapshots, not registration defaults (REWARDS §3).
        // The 40% pool is paused (owner decision 2026-12-22, vault ADR-0025): self-reported
        // uptime and VRAM must not earn capacity rewards until the benchmark and test tasks
        // exist, so `capacity_measured` stays false and the pool rolls over (§5.2).
        let scoring: Vec<WorkerInfo> = all_workers
            .iter()
            .map(|worker| capacity_scoring_worker(worker, self.current_epoch.epoch_id))
            .collect();
        let distribution = EpochRewardConfig::default()
            .try_distribute(self.current_epoch.reward_budget, &scoring)
            .ok()?;

        // Credit distributed rewards to worker owners / balances
        for (w_id, reward_amount) in &distribution.worker_rewards {
            if *reward_amount == 0 {
                continue;
            }
            if let Some(mut worker) = self.take_worker(tree, w_id) {
                worker.rewards_accumulated =
                    worker.rewards_accumulated.checked_add(*reward_amount)?;
                if !worker.owner_address.is_empty() {
                    let mut owner_acc = self.take_account(tree, &worker.owner_address);
                    owner_acc.balance = owner_acc.balance.checked_add(*reward_amount)?;
                    self.local_accounts
                        .insert(worker.owner_address.clone(), owner_acc);
                }
                self.local_workers.insert(w_id.clone(), worker);
            }
        }

        // Finalize current epoch and write it to the historical index: epoch:info:{epoch_id}
        // Unpaid budget (no tokens, unmeasured capacity) rolls over (REWARDS §5.2-5.3, MVP).
        let carried = distribution.undistributed;
        self.current_epoch.status = EpochStatus::Finalized;
        self.current_epoch.distribution = Some(distribution);
        let hist_key = MirasetApp::epoch_key(self.current_epoch.epoch_id);
        let hist_val = self.current_epoch.to_bytes().ok()?;
        self.put(hist_key, hist_val);

        // Reset epoch tokens and pay out bond that finished unbonding this epoch.
        for worker in all_workers {
            let mut worker = self
                .local_workers
                .remove(&worker.worker_id)
                .unwrap_or(worker);
            worker.epoch_tokens = 0;
            worker.capacity_reported = false;
            worker.penalty_marked = false;
            let released = std::mem::take(&mut worker.unbonding);
            if released > 0 {
                let mut owner = self.take_account(tree, &worker.owner_address);
                owner.balance = owner.balance.checked_add(released)?;
                self.local_accounts
                    .insert(worker.owner_address.clone(), owner);
            }
            self.local_workers.insert(worker.worker_id.clone(), worker);
        }

        // Advance to next active epoch: a fresh budget plus what this epoch did not pay out.
        // Receipts admitted for it while this epoch was closing keep their place: their count
        // becomes its receipt total, and their challenge deadlines gate its own close (global
        // windows derive the deadline from the opening time; per-receipt windows carry the
        // latest deadline collected during the close).
        let next = EpochInfo::new(
            self.current_epoch.epoch_id.checked_add(1)?,
            now_secs,
            self.params.epoch_reward_budget.checked_add(carried)?,
        );
        let closing = std::mem::replace(&mut self.current_epoch, next);
        self.current_epoch.total_receipts = closing.next_early_receipts;
        self.current_epoch.pending_finalize_at =
            if closing.next_early_receipts > 0 && settlement_windows_are_global(&self.params) {
                now_secs
                    .checked_add(self.params.submit_window_seconds)?
                    .checked_add(self.params.challenge_window_seconds)?
            } else {
                closing.next_pending_finalize_at
            };
        self.epoch_modified = true;
        Some(())
    }

    /// Anchor one PoCC receipt (SOW §8 submit step). Escrow is reserved and the job stays
    /// unpaid until epoch finalization. Every check runs before anything changes, so a receipt
    /// that fails (`None`) leaves the state unchanged and block production can try it in place.
    pub(super) fn apply_receipt<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        receipt: &ComputeReceipt,
    ) -> Option<()> {
        let coordinator_key = self.params.coordinator_key(&receipt.coordinator)?;
        let closing = self.current_epoch.status == EpochStatus::Closing;
        let epoch_id = self.admission_epoch_id()?;

        let t_key = MirasetApp::task_key(&receipt.task_id);
        if self.job_known(tree, &receipt.task_id) {
            return None; // duplicate task replay
        }

        // The worker must be registered with a bond (ADR-0007) and must have signed.
        let worker = self
            .local_workers
            .get(&receipt.worker_id)
            .cloned()
            .or_else(|| MirasetApp::read_worker(tree, &receipt.worker_id))?;
        if !worker.active || worker.stake < MIN_WORKER_BOND || worker.owner_address.is_empty() {
            return None;
        }
        let worker_key = self.registered_key(tree, &worker.owner_address)?;
        // Both signatures, through the node's cache when it has one. Checked after the cheap
        // state checks above; any failure refuses the receipt, so the order does not change
        // which receipts apply.
        if !self.signatures.is_detached() {
            match &self.receipt_cache {
                Some(cache) => cache
                    .verify_receipt(receipt, self.network, &coordinator_key, &worker_key)
                    .ok()?,
                None => {
                    receipt
                        .verify_signature(self.network, &coordinator_key)
                        .ok()?;
                    receipt
                        .verify_worker_signature(&worker_key, self.network)
                        .ok()?;
                }
            }
        }

        if receipt.client_address.is_empty() || !receipt.client_confirmed {
            return None;
        }
        if receipt.tokens_computed == 0 || has_uppercase(&receipt.client_address) {
            return None;
        }
        // A worker paying itself moves nothing but would earn compute-pool tokens.
        if receipt.client_address == worker.owner_address {
            return None;
        }
        let now_secs = self.block_time_ms / 1000;
        // While the epoch is closing, new receipts belong to the next epoch, whose submit window
        // has not opened yet; the close itself is the admission window for them.
        if !closing
            && !submit_window_open(&self.params, self.current_epoch.start_timestamp, now_secs)
        {
            return None;
        }
        let cost = receipt
            .tokens_computed
            .checked_mul(self.params.price_per_token)?;
        if receipt.client_cost != cost
            || receipt.worker_reward != cost
            || receipt.price_per_token != self.params.price_per_token
            || receipt.epoch_id != epoch_id
        {
            return None;
        }
        // SOW §6.3: the anchor binds epoch, time, and the job/response hashes.
        if receipt.request_hash.is_empty()
            || receipt.response_stream_hash.is_empty()
            || receipt.worker_pubkey != worker_key.to_hex()
            || receipt.timestamp_start == 0
            || receipt.timestamp_end < receipt.timestamp_start
            || receipt.timestamp_end > now_secs
            || receipt.timestamp_start < self.current_epoch.start_timestamp
            || receipt.proof_hash != receipt.anchor_hex()
        {
            return None;
        }
        let mut escrow = self.escrow(tree, &receipt.task_id)?;
        if escrow.status != EscrowStatus::Open
            || escrow.client != receipt.client_address
            || escrow.amount < cost
            || receipt.tokens_computed > escrow.max_tokens
            || escrow.model_id != receipt.model_hash
            || escrow.request_hash != receipt.request_hash
            || escrow.assigned_worker != receipt.worker_id
        {
            return None;
        }

        if closing {
            // A next-epoch receipt admitted during the close: it counts toward the next epoch,
            // and its challenge deadline gates that epoch's close (global windows derive theirs
            // from the opening time, per-receipt windows carry the latest deadline).
            self.current_epoch.next_early_receipts =
                self.current_epoch.next_early_receipts.checked_add(1)?;
            if !settlement_windows_are_global(&self.params) {
                let deadline = receipt_finalize_deadline(
                    &self.params,
                    self.current_epoch.start_timestamp,
                    now_secs,
                );
                if deadline > self.current_epoch.next_pending_finalize_at {
                    self.current_epoch.next_pending_finalize_at = deadline;
                }
            }
        } else {
            let deadline = receipt_finalize_deadline(
                &self.params,
                self.current_epoch.start_timestamp,
                now_secs,
            );
            if deadline > self.current_epoch.pending_finalize_at {
                self.current_epoch.pending_finalize_at = deadline;
            }
            self.current_epoch.total_receipts = self.current_epoch.total_receipts.checked_add(1)?;
        }

        escrow.status = EscrowStatus::Reserved;
        let job = PendingJob {
            task_id: receipt.task_id.clone(),
            client: receipt.client_address.clone(),
            worker_id: receipt.worker_id.clone(),
            owner: worker.owner_address.clone(),
            coordinator: receipt.coordinator.clone(),
            tokens: receipt.tokens_computed,
            cost,
            model_id: receipt.model_hash.clone(),
            request_hash: receipt.request_hash.clone(),
            response_stream_hash: receipt.response_stream_hash.clone(),
            epoch_id: receipt.epoch_id,
            timestamp_start: receipt.timestamp_start,
            timestamp_end: receipt.timestamp_end,
            price_per_token: receipt.price_per_token,
            proof_hash: receipt.proof_hash.clone(),
            submitted_at: now_secs,
            challenged: false,
        };
        self.push_index(tree, epoch_id, &receipt.task_id, true)?;
        self.local_escrows.insert(receipt.task_id.clone(), escrow);
        self.local_jobs.insert(receipt.task_id.clone(), job);
        self.local_tasks.insert(receipt.task_id.clone());
        self.put(t_key, b"submitted".to_vec());
        self.epoch_modified = true;
        Some(())
    }

    /// Settle the closing epoch's records in index order (jobs first, then escrows), at most
    /// `close_records_per_block` per block (owner decision 2026-12-22). Called by every block
    /// after its payload, including empty blocks, so the cursor advances without transactions;
    /// the block that reaches the end distributes rewards and opens the next epoch.
    pub(super) fn advance_epoch_close<K: KVStore>(&mut self, tree: &Tree<'_, '_, K>) -> Option<()> {
        if self.current_epoch.status != EpochStatus::Closing {
            return Some(());
        }
        let epoch_id = self.current_epoch.epoch_id;
        let job_count = self.index_count(tree, MirasetApp::epoch_jobs_key(epoch_id));
        let escrow_count = self.index_count(tree, MirasetApp::epoch_escrows_key(epoch_id));
        let total = job_count.checked_add(escrow_count)?;
        let mut cursor = self.current_epoch.close_cursor;
        if cursor > total {
            return None; // the index shrank under the cursor: refuse the block
        }
        let end = cursor
            .saturating_add(self.params.close_records_per_block)
            .min(total);
        while cursor < end {
            if cursor < job_count {
                let id = self.index_id(tree, epoch_id, cursor, true)?;
                if self.settle_job(tree, &id, epoch_id)? {
                    self.delete_settled_records(&id, true, epoch_id, cursor);
                }
            } else {
                let seq = cursor - job_count;
                let id = self.index_id(tree, epoch_id, seq, false)?;
                if self.refund_escrow(tree, &id, epoch_id)? {
                    self.delete_settled_records(&id, false, epoch_id, seq);
                }
            }
            cursor = cursor.checked_add(1)?;
        }
        self.current_epoch.close_cursor = cursor;
        self.epoch_modified = true;
        if cursor == total {
            self.finish_epoch_close(tree)?;
        }
        Some(())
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
        epoch_id: u64,
    ) -> Option<bool> {
        let job = match self.local_jobs.get(task_id) {
            Some(job) => job.clone(),
            None => {
                let Some(raw) = tree.app_state(&MirasetApp::job_key(task_id)) else {
                    return Some(false);
                };
                let Ok(job) = PendingJob::from_bytes(&raw) else {
                    return Some(false);
                };
                job
            }
        };
        if job.epoch_id != epoch_id {
            return Some(false);
        }
        let Some(escrow) = self.escrow(tree, task_id) else {
            return Some(false);
        };
        if escrow.status != EscrowStatus::Reserved {
            return Some(false);
        }
        if job.challenged {
            self.credit(&job.client, tree, escrow.amount)?;
            self.put_closed(MirasetApp::task_key(task_id), b"refunded".to_vec());
        } else {
            self.credit(&job.owner, tree, job.cost)?;
            let refund = escrow.amount.checked_sub(job.cost)?;
            if refund > 0 {
                self.credit(&job.client, tree, refund)?;
            }
            if let Some(mut worker) = self.take_worker(tree, &job.worker_id) {
                let penalized = worker.penalty_marked && worker.penalized_epoch == epoch_id;
                if !penalized {
                    worker.epoch_tokens = worker.epoch_tokens.checked_add(job.tokens)?;
                    self.current_epoch.total_tokens =
                        self.current_epoch.total_tokens.checked_add(job.tokens)?;
                }
                worker.completed_tasks = worker.completed_tasks.checked_add(1)?;
                self.local_workers.insert(job.worker_id.clone(), worker);
            }
            self.put_closed(MirasetApp::task_key(task_id), b"settled".to_vec());
        }
        self.epoch_modified = true;
        Some(true)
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
                self.epoch_modified = true;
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

    fn escrow<K: KVStore>(&self, tree: &Tree<'_, '_, K>, job_id: &str) -> Option<JobEscrow> {
        if let Some(escrow) = self.local_escrows.get(job_id) {
            return Some(escrow.clone());
        }
        let key = MirasetApp::escrow_key(job_id);
        if let Some(raw) = self.closed.writes.get(&key) {
            return JobEscrow::from_bytes(raw).ok();
        }
        JobEscrow::from_bytes(&tree.app_state(&key)?).ok()
    }

    fn job<K: KVStore>(&self, tree: &Tree<'_, '_, K>, task_id: &str) -> Option<PendingJob> {
        if let Some(job) = self.local_jobs.get(task_id) {
            return Some(job.clone());
        }
        let raw = tree.app_state(&MirasetApp::job_key(task_id))?;
        PendingJob::from_bytes(&raw).ok()
    }

    fn job_known<K: KVStore>(&self, tree: &Tree<'_, '_, K>, task_id: &str) -> bool {
        self.local_tasks.contains(task_id)
            || tree.app_state(&MirasetApp::task_key(task_id)).is_some()
    }

    /// The epoch new escrows and receipts belong to: the current one, or the next while this one
    /// is closing (owner decision 2026-12-22: the network keeps accepting for the next epoch
    /// during the close).
    fn admission_epoch_id(&self) -> Option<u64> {
        if self.current_epoch.status == EpochStatus::Closing {
            self.current_epoch.epoch_id.checked_add(1)
        } else {
            Some(self.current_epoch.epoch_id)
        }
    }

    /// The number of ids in the index stored under `count_key`, seeing this block's own writes.
    fn index_count<K: KVStore>(&self, tree: &Tree<'_, '_, K>, count_key: Vec<u8>) -> u64 {
        self.updates
            .get_insert(&count_key)
            .and_then(|bytes| <[u8; 8]>::try_from(bytes.as_slice()).ok())
            .map(u64::from_be_bytes)
            .or_else(|| {
                tree.app_state(&count_key)
                    .and_then(|bytes| <[u8; 8]>::try_from(bytes.as_slice()).ok())
                    .map(u64::from_be_bytes)
            })
            .unwrap_or(0)
    }

    /// The id at `seq` of the epoch's job (`jobs`) or escrow index, seeing this block's writes.
    fn index_id<K: KVStore>(
        &self,
        tree: &Tree<'_, '_, K>,
        epoch_id: u64,
        seq: u64,
        jobs: bool,
    ) -> Option<String> {
        let key = if jobs {
            MirasetApp::epoch_job_entry_key(epoch_id, seq)
        } else {
            MirasetApp::epoch_escrow_entry_key(epoch_id, seq)
        };
        let bytes = self
            .updates
            .get_insert(&key)
            .cloned()
            .or_else(|| tree.app_state(&key))?;
        String::from_utf8(bytes).ok()
    }

    /// Append `id` to `epoch_id`'s index: one entry key plus the counter (owner decision
    /// 2026-12-22). Per-entry keys keep the cost of an id constant and let one block touch two
    /// epochs without dropping either index.
    fn push_index<K: KVStore>(
        &mut self,
        tree: &Tree<'_, '_, K>,
        epoch_id: u64,
        id: &str,
        jobs: bool,
    ) -> Option<()> {
        let count_key = if jobs {
            MirasetApp::epoch_jobs_key(epoch_id)
        } else {
            MirasetApp::epoch_escrows_key(epoch_id)
        };
        let seq = self.index_count(tree, count_key.clone());
        let entry_key = if jobs {
            MirasetApp::epoch_job_entry_key(epoch_id, seq)
        } else {
            MirasetApp::epoch_escrow_entry_key(epoch_id, seq)
        };
        self.put(entry_key, id.as_bytes().to_vec());
        self.put(count_key, seq.checked_add(1)?.to_be_bytes().to_vec());
        Some(())
    }

    fn credit<K: KVStore>(
        &mut self,
        address: &str,
        tree: &Tree<'_, '_, K>,
        amount: u64,
    ) -> Option<()> {
        if amount == 0 {
            return Some(());
        }
        let mut account = self.take_account(tree, address);
        account.balance = account.balance.checked_add(amount)?;
        self.local_accounts.insert(address.to_string(), account);
        Some(())
    }

    /// Write the changed state in deterministic order and compute the state commitment root.
    pub(super) fn finish(mut self) -> Option<(AppStateUpdates, [u8; 32])> {
        if self.worker_ids_modified {
            self.worker_ids.sort();
            let val = serde_json::to_vec(&self.worker_ids).ok()?;
            self.put(WORKER_IDS_KEY.to_vec(), val);
        }

        if self.epoch_modified {
            let val = self.current_epoch.to_bytes().ok()?;
            self.put(MirasetApp::current_epoch_key(), val.clone());
            // Also keep current epoch synced under its indexed key epoch:info:{epoch_id}
            self.put(MirasetApp::epoch_key(self.current_epoch.epoch_id), val);
        }
        for (job_id, escrow) in std::mem::take(&mut self.local_escrows) {
            let val = serde_json::to_vec(&escrow).ok()?;
            self.put(MirasetApp::escrow_key(&job_id), val);
        }
        for (task_id, job) in std::mem::take(&mut self.local_jobs) {
            let val = serde_json::to_vec(&job).ok()?;
            self.put(MirasetApp::job_key(&task_id), val);
        }

        for (w_id, history) in std::mem::take(&mut self.local_slashes) {
            let val = serde_json::to_vec(&history).ok()?;
            self.put(MirasetApp::slash_history_key(&w_id), val);
        }
        // Apply worker and then account updates in deterministic BTreeMap order
        for (w_id, worker) in std::mem::take(&mut self.local_workers) {
            let val = serde_json::to_vec(&worker).ok()?;
            self.put(MirasetApp::worker_key(&w_id), val);
        }
        // A zero allowance reads as absent, so it is deleted rather than stored (TODO 8.5.1).
        for ((client, coordinator), remaining) in std::mem::take(&mut self.local_allowances) {
            let key = MirasetApp::allowance_key(&client, &coordinator);
            if remaining == 0 {
                self.delete(key);
            } else {
                self.put(key, remaining.to_be_bytes().to_vec());
            }
        }
        for (addr, key) in std::mem::take(&mut self.local_keys) {
            self.put(MirasetApp::public_key_key(&addr), key.as_bytes().to_vec());
        }
        for (addr, acc) in std::mem::take(&mut self.local_accounts) {
            let val = serde_json::to_vec(&acc).ok()?;
            self.put(MirasetApp::account_key(&addr), val);
        }

        // The trial copies are gone by now, so this does not copy the records.
        let closed = Arc::unwrap_or_clone(self.closed);
        for (key, value) in closed.writes {
            if self.updates.get_insert(&key).is_none() {
                self.updates.insert(key, value);
            }
        }
        // The commitment covers every write and every deletion (as an empty value).
        let refs: Vec<(&[u8], &[u8])> = self
            .updates
            .inserts()
            .map(|(k, v)| (k.as_slice(), v.as_slice()))
            .chain(self.updates.deletes().map(|k| (k.as_slice(), &[][..])))
            .collect();
        let state_root = compute_state_commitment(&refs);
        self.updates
            .insert(MirasetApp::state_commitment_key(), state_root.to_vec());
        Some((self.updates, state_root))
    }
}

/// Whether `tx` calls a system module rather than moving funds to an account. Any other
/// recipient, including a `system:` module without a payload, is a plain transfer.
pub(super) fn is_system_call(tx: &Transaction) -> bool {
    match tx.recipient.as_str() {
        "system:allowance" => true,
        "system:escrow"
        | "system:escrow_cancel"
        | "system:challenge"
        | "system:worker_registry"
        | "system:epoch_manager" => !tx.payload.is_empty(),
        _ => is_rotation(tx),
    }
}

fn has_uppercase(address: &str) -> bool {
    address.bytes().any(|b| b.is_ascii_uppercase())
}

/// Append `record`, keeping only the newest `MAX_SLASH_HISTORY` entries.
fn push_bounded(mut history: Vec<SlashRecord>, record: SlashRecord) -> Vec<SlashRecord> {
    history.push(record);
    let excess = history.len().saturating_sub(MAX_SLASH_HISTORY);
    history.drain(..excess);
    history
}

/// Burn `amount` from active stake, then from bond still unbonding.
fn apply_slash(worker: &mut WorkerInfo, amount: u64) {
    let from_stake = amount.min(worker.stake);
    worker.stake -= from_stake;
    let rest = amount - from_stake;
    worker.unbonding -= rest.min(worker.unbonding);
    if worker.stake < MIN_WORKER_BOND {
        worker.active = false;
    }
}

/// Capacity score inputs for `epoch_id`. Registration VRAM and the default uptime do not count;
/// a proven dispute zeros the compute score for that epoch (REWARDS §5.2, §8).
fn capacity_scoring_worker(worker: &WorkerInfo, epoch_id: u64) -> WorkerInfo {
    let mut scoring = worker.clone();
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

#[cfg(test)]
mod slash_history_tests {
    use super::*;

    fn record(epoch_id: u64) -> SlashRecord {
        SlashRecord {
            epoch_id,
            block_time_ms: epoch_id,
            amount: 1,
            stake_after: 0,
            unbonding_after: 0,
            cause: SlashCause::Governance {
                reason: "test".to_string(),
            },
        }
    }

    #[test]
    fn push_bounded_keeps_the_newest_records_oldest_first() {
        let mut history = Vec::new();
        for epoch in 0..(MAX_SLASH_HISTORY as u64 + 5) {
            history = push_bounded(history, record(epoch));
        }
        assert_eq!(history.len(), MAX_SLASH_HISTORY);
        assert_eq!(history.first().map(|r| r.epoch_id), Some(5));
        assert_eq!(
            history.last().map(|r| r.epoch_id),
            Some(MAX_SLASH_HISTORY as u64 + 4)
        );
    }

    #[test]
    fn push_bounded_below_the_cap_keeps_everything() {
        let history = push_bounded(vec![record(1)], record(2));
        assert_eq!(
            history.iter().map(|r| r.epoch_id).collect::<Vec<_>>(),
            [1, 2]
        );
    }

    #[test]
    fn slash_cause_serializes_with_a_kind_tag() {
        let json = serde_json::to_value(SlashCause::Challenge {
            task_id: "t".to_string(),
            reason: crate::core::types::ChallengeReason::HashMismatch,
        })
        .unwrap_or_default();
        assert_eq!(json["kind"], "challenge");
        assert_eq!(json["task_id"], "t");
    }
}
