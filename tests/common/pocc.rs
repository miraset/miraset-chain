//! PoCC settlement parties for tests (TODO 8.5.1): a genesis coordinator and governance key, and
//! a worker whose owner key registers a bond and signs receipts. Keys are hybrid account keys;
//! fixture transactions always carry the sender's public key, so they are valid whether or not
//! an earlier one has committed.
#![allow(dead_code)]

use miraset_chain::core::types::{
    AllowanceAction, ChallengeAction, ChallengeReason, ComputeReceipt, EscrowCancel, EscrowReserve,
    MIN_WORKER_BOND, NetworkId, ProtocolParams, Transaction, WorkerBondAction,
};
use miraset_chain::crypto::PqSigningKey;

/// The chain id the PoCC test node runs (genesis and `NodeConfig::devnet`).
pub const CHAIN_ID: u64 = 1337;
pub const PRICE_PER_TOKEN: u64 = 2;
pub const EPOCH_REWARD_BUDGET: u64 = 6_845;
/// Short epochs so tests can close one; production default is 3600.
pub const EPOCH_SECONDS: u64 = 1;
/// Longer than the test epoch, so challenge deadlines are per receipt (SOW §8.1).
pub const SUBMIT_WINDOW_SECONDS: u64 = 3_600;
/// Long enough for the next block to carry a challenge; short enough for tests to finalize.
pub const CHALLENGE_WINDOW_SECONDS: u64 = 6;
/// Fee on fixture transactions.
pub const FEE: u64 = 1;
/// 60% of [`EPOCH_REWARD_BUDGET`], what one active worker earns when capacity is unmeasured.
pub const COMPUTE_POOL: u64 = EPOCH_REWARD_BUDGET * 6_000 / 10_000;

pub fn key(seed: u8) -> PqSigningKey {
    PqSigningKey::from_seed(&[seed; 32])
}

pub fn address(key: &PqSigningKey) -> String {
    key.address()
}

/// The hex public key of `key`, as genesis lists protocol authorities.
pub fn public_hex(key: &PqSigningKey) -> String {
    key.public_key().to_hex()
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

pub fn request_hash(task_id: &str) -> String {
    format!("req:{task_id}")
}

pub fn response_hash(task_id: &str) -> String {
    format!("resp:{task_id}")
}

/// Coordinator (seed 200), governance (201) and one worker whose owner is seed 202.
pub struct Pocc {
    pub coordinator: PqSigningKey,
    pub governance: PqSigningKey,
    pub worker_owner: PqSigningKey,
    pub worker_id: String,
    /// What the parties sign for: set it to the node's `network_id()` once the node runs.
    pub network: NetworkId,
}

impl Default for Pocc {
    fn default() -> Self {
        Self::new("worker-h100", 202)
    }
}

impl Pocc {
    pub fn new(worker_id: &str, owner_seed: u8) -> Self {
        Self {
            coordinator: key(200),
            governance: key(201),
            worker_owner: key(owner_seed),
            worker_id: worker_id.to_string(),
            network: NetworkId::default(),
        }
    }

    pub fn params(&self) -> ProtocolParams {
        ProtocolParams {
            coordinators: vec![public_hex(&self.coordinator)],
            governance: vec![public_hex(&self.governance)],
            price_per_token: PRICE_PER_TOKEN,
            epoch_reward_budget: EPOCH_REWARD_BUDGET,
            epoch_seconds: EPOCH_SECONDS,
            submit_window_seconds: SUBMIT_WINDOW_SECONDS,
            challenge_window_seconds: CHALLENGE_WINDOW_SECONDS,
            max_slash_bps: 1_000,
            ..ProtocolParams::default()
        }
    }

    pub fn owner_address(&self) -> String {
        address(&self.worker_owner)
    }

    pub fn governance_address(&self) -> String {
        address(&self.governance)
    }

    /// Genesis accounts the parties need: the worker owner (bond + fees) and governance (fees).
    /// The worker owner funds up to 100 bonds plus test spending; governance pays fees only.
    /// Fixture amounts stay in small test units — only the bond is protocol-scale (base units).
    pub fn genesis_accounts(&self) -> Vec<(String, u64)> {
        vec![
            (self.owner_address(), 100 * MIN_WORKER_BOND + 10_000),
            (self.governance_address(), 1_000),
        ]
    }

    /// The owner registers the worker with the minimum bond.
    pub fn register(&self, nonce: u64) -> Transaction {
        let action = WorkerBondAction::Register {
            worker_id: self.worker_id.clone(),
            bond_amount: MIN_WORKER_BOND,
            vram_gib: 80,
            endpoint: "127.0.0.1:8080".into(),
        };
        let mut tx =
            Transaction::new_worker_bond(self.owner_address(), nonce, FEE, action).unwrap();
        tx.sign_with(&self.worker_owner, self.network, true);
        tx
    }

    /// A receipt for `tokens` output tokens paid by `client`, signed by the coordinator and the
    /// worker, priced at `PRICE_PER_TOKEN`.
    pub fn receipt(&self, task_id: &str, client: &str, tokens: u64) -> ComputeReceipt {
        let cost = tokens * PRICE_PER_TOKEN;
        let now = now_secs();
        let mut receipt = ComputeReceipt::new(
            task_id,
            client,
            &self.worker_id,
            "coordinator-1",
            "model-hash",
            "receipt-anchor",
            tokens,
            cost,
            cost,
        );
        receipt.epoch_id = 0;
        receipt.worker_pubkey = self.worker_owner.public_key().to_hex();
        receipt.request_hash = request_hash(task_id);
        receipt.response_stream_hash = response_hash(task_id);
        receipt.price_per_token = PRICE_PER_TOKEN;
        receipt.timestamp_start = now;
        receipt.timestamp_end = now;
        self.sign(&mut receipt);
        receipt
    }

    /// (Re-)seal the anchor and sign a receipt as coordinator and worker.
    pub fn sign(&self, receipt: &mut ComputeReceipt) {
        if receipt.worker_pubkey.is_empty() {
            receipt.worker_pubkey = self.worker_owner.public_key().to_hex();
        }
        if receipt.price_per_token == 0 {
            receipt.price_per_token = PRICE_PER_TOKEN;
        }
        if receipt.timestamp_end == 0 {
            let now = now_secs();
            receipt.timestamp_start = now;
            receipt.timestamp_end = now;
        }
        receipt.seal_anchor();
        receipt.sign_with(&self.coordinator, self.network);
        receipt.sign_as_worker(&self.worker_owner, self.network);
    }

    /// Lock `amount` for `task_id`. The receipt must name the same model, request hash, and worker.
    pub fn reserve(
        &self,
        client: &PqSigningKey,
        nonce: u64,
        task_id: &str,
        amount: u64,
        max_tokens: u64,
    ) -> Transaction {
        let action = EscrowReserve {
            job_id: task_id.to_string(),
            max_tokens,
            model_id: "model-hash".into(),
            request_hash: request_hash(task_id),
            assigned_worker: self.worker_id.clone(),
        };
        let mut tx = Transaction::new(address(client), nonce, "system:escrow", amount, FEE);
        tx.payload = action.to_bytes().unwrap();
        tx.sign_with(client, self.network, true);
        tx
    }

    /// Client cancels an unused Open escrow and recovers the locked amount.
    pub fn cancel_escrow(&self, client: &PqSigningKey, nonce: u64, task_id: &str) -> Transaction {
        let action = EscrowCancel {
            job_id: task_id.to_string(),
        };
        let mut tx = Transaction::new(address(client), nonce, "system:escrow_cancel", 0, FEE);
        tx.payload = action.to_bytes().unwrap();
        tx.sign_with(client, self.network, true);
        tx
    }

    /// Dispute `task_id`. Upheld only when `reason` is true of the stored job.
    pub fn challenge(
        &self,
        sender: &PqSigningKey,
        nonce: u64,
        task_id: &str,
        reason: ChallengeReason,
    ) -> Transaction {
        let action = ChallengeAction {
            task_id: task_id.to_string(),
            reason,
        };
        let mut tx = Transaction::new(address(sender), nonce, "system:challenge", 0, FEE);
        tx.payload = action.to_bytes().unwrap();
        tx.sign_with(sender, self.network, true);
        tx
    }

    /// Owner-signed capacity snapshot for the current test epoch.
    pub fn report_capacity(
        &self,
        nonce: u64,
        epoch_id: u64,
        uptime_bps: u64,
        vram_gib: u64,
    ) -> Transaction {
        let action = WorkerBondAction::ReportCapacity {
            worker_id: self.worker_id.clone(),
            epoch_id,
            uptime_bps,
            vram_gib,
        };
        let mut tx =
            Transaction::new_worker_bond(self.owner_address(), nonce, FEE, action).unwrap();
        tx.sign_with(&self.worker_owner, self.network, true);
        tx
    }

    /// A governance transaction to a system recipient.
    pub fn governance_tx(&self, nonce: u64, recipient: &str, payload: Vec<u8>) -> Transaction {
        let mut tx = Transaction::new(self.governance_address(), nonce, recipient, 0, FEE);
        tx.payload = payload;
        tx.sign_with(&self.governance, self.network, true);
        tx
    }

    /// `client` allows the fixture coordinator to charge it up to `amount` (TODO 8.5.1).
    pub fn allow(&self, client: &PqSigningKey, nonce: u64, amount: u64) -> Transaction {
        let action = AllowanceAction {
            coordinator: address(&self.coordinator),
            amount,
        };
        let mut tx = Transaction::new(address(client), nonce, "system:allowance", 0, FEE);
        tx.payload = action.to_bytes().unwrap();
        tx.sign_with(client, self.network, true);
        tx
    }

    /// Governance closes `epoch_id`.
    pub fn close_epoch(&self, nonce: u64, epoch_id: u64) -> Transaction {
        self.governance_tx(
            nonce,
            "system:epoch_manager",
            epoch_id.to_be_bytes().to_vec(),
        )
    }
}

/// Wait until the current epoch has lasted `EPOCH_SECONDS` of committed block time.
pub fn wait_epoch_over<K, N>(node: &miraset_chain::node::MirasetNode<K, N>)
where
    K: hotstuff_rs::block_tree::pluggables::KVStore,
    N: hotstuff_rs::networking::network::Network + 'static,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !node.epoch_may_close() {
        assert!(
            std::time::Instant::now() < deadline,
            "epoch never became closable"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
