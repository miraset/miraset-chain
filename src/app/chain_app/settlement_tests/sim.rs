//! A chain in memory for the settlement tests: real signed transactions and receipts, executed
//! block by block with a small per-block settlement budget, checking after every block that no
//! value appears or disappears.

use super::super::*;
use crate::core::types::{
    ChallengeAction, ChallengeReason, ComputeReceipt, EpochInfo, EscrowReserve, EscrowStatus,
    JobEscrow, MIN_WORKER_BOND, WorkerBondAction, WorkerInfo,
};
use crate::crypto::PqSigningKey;
use crate::node::init_genesis_with_params;
use crate::storage::MemKVStore;
use hotstuff_rs::block_tree::accessors::internal::{BlockTreeSingleton, BlockTreeWriteBatch};
use std::collections::{BTreeMap, BTreeSet};

pub(super) const PRICE: u64 = 2;
pub(super) const TOKENS: u64 = 10;
pub(super) const COST: u64 = PRICE * TOKENS;
pub(super) const PREPAY: u64 = 50;
pub(super) const BUDGET: u64 = 1_000;
pub(super) const EPOCH_SECONDS: u64 = 100;
const FEE: u64 = 1;
const FUNDS: u64 = 10 * MIN_WORKER_BOND;
const BLOCK_SECONDS: u64 = 1;
const START_SECONDS: u64 = 1_000_000;

pub(super) fn key(seed: u8) -> PqSigningKey {
    PqSigningKey::from_seed(&[seed; 32])
}

pub(super) struct Sim {
    tree: BlockTreeSingleton<MemKVStore>,
    pub(super) governance: PqSigningKey,
    pub(super) coordinator: PqSigningKey,
    pub(super) client: PqSigningKey,
    /// Owner of `worker-0` and of `worker-1`.
    pub(super) owners: [PqSigningKey; 2],
    nonces: BTreeMap<String, u64>,
    pub(super) now: u64,
    /// Every account and worker that can hold value.
    accounts: Vec<String>,
    workers: BTreeSet<String>,
    jobs: BTreeSet<String>,
    /// Every key any block wrote.
    written: BTreeSet<Vec<u8>>,
    genesis_supply: u64,
    earlier_emission: u64,
    fees: u64,
    burned: u64,
}

impl Sim {
    /// Per-receipt windows: a receipt can be challenged for `EPOCH_SECONDS / 2` seconds.
    pub(super) fn new(close_records_per_block: u64) -> Self {
        Self::with_params(ProtocolParams {
            close_records_per_block,
            submit_window_seconds: EPOCH_SECONDS,
            challenge_window_seconds: EPOCH_SECONDS / 2,
            ..ProtocolParams::default()
        })
    }

    /// The windows, budget and settlement limit of `params`, with this chain's keys and price.
    pub(super) fn with_params(params: ProtocolParams) -> Self {
        let (governance, coordinator, client) = (key(1), key(2), key(3));
        let owners = [key(4), key(5)];
        let params = ProtocolParams {
            governance: vec![governance.public_key().to_hex()],
            coordinators: vec![coordinator.public_key().to_hex()],
            price_per_token: PRICE,
            epoch_reward_budget: if params.epoch_reward_budget
                == ProtocolParams::default().epoch_reward_budget
            {
                BUDGET
            } else {
                params.epoch_reward_budget
            },
            epoch_seconds: EPOCH_SECONDS,
            ..params
        };
        let accounts: Vec<String> = [&governance, &coordinator, &client, &owners[0], &owners[1]]
            .iter()
            .map(|key| key.address())
            .collect();
        let funded: Vec<(&str, u64)> = accounts.iter().map(|a| (a.as_str(), FUNDS)).collect();
        let store = MemKVStore::new();
        let validators = [(key(9).public_key().clone(), 1)];
        init_genesis_with_params(store.clone(), 1337, &validators, &funded, &params);
        // SAFETY: the test owns the store; no replica runs on it.
        let tree = unsafe { BlockTreeSingleton::new_unsafe(store) };
        let genesis_supply = FUNDS * accounts.len() as u64;
        let mut sim = Self {
            tree,
            governance,
            coordinator,
            client,
            owners,
            nonces: BTreeMap::new(),
            now: START_SECONDS,
            accounts,
            workers: BTreeSet::new(),
            jobs: BTreeSet::new(),
            written: BTreeSet::new(),
            genesis_supply,
            earlier_emission: 0,
            fees: 0,
            burned: 0,
        };
        let registrations = vec![sim.register(0), sim.register(1)];
        sim.block(registrations, vec![]);
        sim
    }

    fn tx(&mut self, from: &PqSigningKey, to: &str, amount: u64, payload: Vec<u8>) -> Transaction {
        let nonce = self.nonces.entry(from.address()).or_default();
        let mut tx = Transaction::new(from.address(), *nonce, to, amount, FEE);
        *nonce += 1;
        tx.payload = payload;
        tx.sign_with(from, TEST_NETWORK, true);
        tx
    }

    fn worker_tx(
        &mut self,
        from: PqSigningKey,
        amount: u64,
        action: &WorkerBondAction,
    ) -> Transaction {
        self.tx(
            &from,
            "system:worker_registry",
            amount,
            action.to_bytes().unwrap(),
        )
    }

    pub(super) fn register(&mut self, index: usize) -> Transaction {
        let worker_id = format!("worker-{index}");
        self.workers.insert(worker_id.clone());
        let action = WorkerBondAction::Register {
            worker_id,
            bond_amount: MIN_WORKER_BOND,
            vram_gib: 24,
            endpoint: String::new(),
        };
        self.worker_tx(self.owners[index].clone(), MIN_WORKER_BOND, &action)
    }

    pub(super) fn unbond(&mut self, index: usize, amount: u64) -> Transaction {
        let action = WorkerBondAction::Unbond {
            worker_id: format!("worker-{index}"),
            amount,
        };
        self.worker_tx(self.owners[index].clone(), 0, &action)
    }

    pub(super) fn slash(&mut self, index: usize) -> Transaction {
        let action = WorkerBondAction::Slash {
            worker_id: format!("worker-{index}"),
            slash_amount: 0,
            reason: "test".into(),
        };
        self.worker_tx(self.governance.clone(), 0, &action)
    }

    pub(super) fn escrow(&mut self, job: &str, worker: usize) -> Transaction {
        self.jobs.insert(job.to_string());
        let action = EscrowReserve {
            job_id: job.into(),
            max_tokens: TOKENS,
            model_id: "model".into(),
            request_hash: format!("req-{job}"),
            assigned_worker: format!("worker-{worker}"),
        };
        let client = self.client.clone();
        self.tx(&client, "system:escrow", PREPAY, action.to_bytes().unwrap())
    }

    pub(super) fn challenge(&mut self, job: &str) -> Transaction {
        let action = ChallengeAction {
            task_id: job.into(),
            reason: ChallengeReason::CoordinatorRetract,
        };
        let coordinator = self.coordinator.clone();
        self.tx(
            &coordinator,
            "system:challenge",
            0,
            action.to_bytes().unwrap(),
        )
    }

    pub(super) fn close(&mut self, epoch_id: u64) -> Transaction {
        let governance = self.governance.clone();
        let payload = epoch_id.to_be_bytes().to_vec();
        self.tx(&governance, "system:epoch_manager", 0, payload)
    }

    /// Forget a transaction that was made but did not apply.
    pub(super) fn undo_nonce(&mut self, tx: &Transaction) {
        self.nonces.insert(tx.sender.clone(), tx.nonce);
    }

    /// A receipt for work that started and ended at `at`, in the epoch that is current now.
    pub(super) fn receipt(&self, job: &str, worker: usize, at: u64) -> ComputeReceipt {
        self.receipt_for_epoch(job, worker, at, self.current().epoch_id)
    }

    pub(super) fn receipt_for_epoch(
        &self,
        job: &str,
        worker: usize,
        at: u64,
        epoch_id: u64,
    ) -> ComputeReceipt {
        let owner = &self.owners[worker];
        let mut receipt = ComputeReceipt::new(
            job,
            self.client.address(),
            format!("worker-{worker}"),
            "coordinator",
            "model",
            "anchor",
            TOKENS,
            COST,
            COST,
        );
        receipt.epoch_id = epoch_id;
        receipt.worker_pubkey = owner.public_key().to_hex();
        receipt.request_hash = format!("req-{job}");
        receipt.response_stream_hash = format!("resp-{job}");
        receipt.price_per_token = PRICE;
        receipt.timestamp_start = at;
        receipt.timestamp_end = at;
        receipt.seal_anchor();
        receipt.sign_with(&self.coordinator, TEST_NETWORK);
        receipt.sign_as_worker(owner, TEST_NETWORK);
        receipt
    }

    /// Execute and commit the next block; `false` (and no change) if it is invalid.
    pub(super) fn try_block(
        &mut self,
        transactions: Vec<Transaction>,
        receipts: Vec<ComputeReceipt>,
    ) -> bool {
        let time = self.now + BLOCK_SECONDS;
        let fees = transactions.len() as u64 * FEE;
        let payload = BlockPayload::new(transactions, receipts).with_timestamp_ms(time * 1_000);
        let executed = {
            let view = self.tree.app_view(None).unwrap();
            MirasetApp::compute_state_updates_with_commitment(&view, &payload, TEST_NETWORK)
        };
        let Some((updates, _)) = executed else {
            return false;
        };
        self.written
            .extend(updates.inserts().map(|(key, _)| key.clone()));
        let mut batch = BlockTreeWriteBatch::new_unsafe();
        batch.apply_app_state_updates(&updates);
        self.tree.write(batch);
        self.now = time;
        self.fees += fees;
        self.burned = self.workers.iter().map(|id| self.burned_from(id)).sum();
        self.assert_value_is_conserved();
        true
    }

    pub(super) fn block(&mut self, transactions: Vec<Transaction>, receipts: Vec<ComputeReceipt>) {
        assert!(self.try_block(transactions, receipts), "the block is valid");
    }

    /// Let block time pass until the current epoch may close (its receipts' windows are over).
    pub(super) fn wait_until_closable(&mut self) {
        let epoch = self.current();
        let end = (epoch.start_timestamp + EPOCH_SECONDS).max(epoch.pending_finalize_at);
        self.now = self.now.max(end);
    }

    /// Run empty blocks until epoch `epoch_id` is finalized; returns how many it took.
    pub(super) fn settle(&mut self, epoch_id: u64) -> u64 {
        const LIMIT: u64 = 1_000;
        for blocks in 0..LIMIT {
            if self.epoch(epoch_id).distribution.is_some() {
                return blocks;
            }
            self.block(vec![], vec![]);
        }
        panic!("epoch {epoch_id} never finalized");
    }

    /// Damage the committed state: replace or delete the value of `key`.
    pub(super) fn overwrite(&mut self, key: &[u8], value: Option<&[u8]>) {
        let mut updates = AppStateUpdates::new();
        match value {
            Some(value) => updates.insert(key.to_vec(), value.to_vec()),
            None => updates.delete(key.to_vec()),
        }
        let mut batch = BlockTreeWriteBatch::new_unsafe();
        batch.apply_app_state_updates(&updates);
        self.tree.write(batch);
    }

    /// Every state key that holds a value now.
    pub(super) fn keys(&self) -> BTreeSet<Vec<u8>> {
        let live = |key: &&Vec<u8>| self.raw(key).is_some();
        self.written.iter().filter(live).cloned().collect()
    }

    pub(super) fn raw(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.tree.committed_app_state(key)
    }

    pub(super) fn current(&self) -> EpochInfo {
        EpochInfo::from_bytes(&self.raw(&MirasetApp::current_epoch_key()).unwrap()).unwrap()
    }

    pub(super) fn epoch(&self, epoch_id: u64) -> EpochInfo {
        EpochInfo::from_bytes(&self.raw(&MirasetApp::epoch_key(epoch_id)).unwrap()).unwrap()
    }

    pub(super) fn worker(&self, index: usize) -> WorkerInfo {
        self.worker_by_id(&format!("worker-{index}")).unwrap()
    }

    fn worker_by_id(&self, id: &str) -> Option<WorkerInfo> {
        WorkerInfo::from_bytes(&self.raw(&MirasetApp::worker_key(id))?).ok()
    }

    pub(super) fn balance(&self, address: &str) -> u64 {
        self.raw(&MirasetApp::account_key(address))
            .and_then(|raw| AccountState::from_bytes(&raw).ok())
            .unwrap_or_default()
            .balance
    }

    pub(super) fn status(&self, job: &str) -> Option<String> {
        String::from_utf8(self.raw(&MirasetApp::task_key(job))?).ok()
    }

    fn burned_from(&self, worker_id: &str) -> u64 {
        self.raw(&MirasetApp::slash_history_key(worker_id))
            .and_then(|raw| {
                serde_json::from_slice::<Vec<crate::core::types::SlashRecord>>(&raw).ok()
            })
            .unwrap_or_default()
            .iter()
            .map(|record| record.amount)
            .sum()
    }

    /// Rewards minted so far: what the workers' records add up to.
    pub(super) fn minted(&self) -> u64 {
        let ids = self.workers.iter();
        ids.filter_map(|id| self.worker_by_id(id))
            .map(|worker| worker.rewards_accumulated)
            .sum()
    }

    /// The chain's own count of minted rewards.
    pub(super) fn emission(&self) -> u64 {
        MirasetApp::stored_u64(self.raw(&MirasetApp::emission_key()))
    }

    /// Pretend that earlier epochs minted `amount`.
    pub(super) fn set_emission(&mut self, amount: u64) {
        self.earlier_emission = amount - self.minted();
        self.overwrite(&MirasetApp::emission_key(), Some(&amount.to_be_bytes()));
    }

    fn assert_value_is_conserved(&self) {
        assert_eq!(self.emission(), self.earlier_emission + self.minted());
        let balances: u64 = self.accounts.iter().map(|a| self.balance(a)).sum();
        let bonds: u64 = self
            .workers
            .iter()
            .filter_map(|id| self.worker_by_id(id))
            .map(|worker| worker.stake + worker.unbonding)
            .sum();
        let locked: u64 = self
            .jobs
            .iter()
            .filter_map(|id| JobEscrow::from_bytes(&self.raw(&MirasetApp::escrow_key(id))?).ok())
            .filter(|escrow| matches!(escrow.status, EscrowStatus::Open | EscrowStatus::Reserved))
            .map(|escrow| escrow.amount)
            .sum();
        assert_eq!(
            balances + bonds + locked + self.burned + self.fees,
            self.genesis_supply + self.minted(),
            "accounts + bonds + escrows + burned + fees = genesis + minted"
        );
    }
}
