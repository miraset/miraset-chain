use super::witness_pruning::WitnessPruner;
use crate::crypto::PqPublicKey;
use hotstuff_rs::block_tree::accessors::public::BlockTreeCamera;
use hotstuff_rs::block_tree::pluggables::KVStore;
use hotstuff_rs::events::{
    CollectTCEvent, CommitBlockEvent, EndSyncEvent, StartSyncEvent, StartViewEvent,
    ViewTimeoutEvent,
};
use hotstuff_rs::networking::network::Network;
use hotstuff_rs::replica::{Replica, ReplicaSpec};
use hotstuff_rs::types::data_types::{BlockHeight, CryptoHash, Power};
use hotstuff_rs::types::update_sets::AppStateUpdates;
use hotstuff_rs::types::validator_set::{ValidatorSet, ValidatorSetState};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tokio::sync::broadcast;

use crate::app::MirasetApp;
use crate::app::chain_app::block_budget::BlockBudget;
use crate::consensus::SafetyHalt;
use crate::core::key_rotation::is_rotation;
use crate::core::types::{
    AccountState, BlockPayload, CommitEvent, ComputeReceipt, EpochInfo, JobEscrow, NetworkId,
    ProtocolParams, SlashRecord, Transaction, WorkerInfo, compute_state_commitment,
};
use crate::mempool::Mempool;
use crate::node::admission::{self, AdmissionError};
use crate::node::block_contents::BlockContents;
use crate::node::config::NodeConfig;
use crate::observability::{
    AdmissionKind, AdmissionReject, Lifecycle, NodeMetrics, NotReadyReason, ReadinessInput,
    ScrapeState, evaluate_readiness, view_trace,
};
use crate::storage::{
    RecoveryMetadata, STORAGE_SCHEMA_VERSION, read_recovery_metadata, validate_recovery_state,
    write_recovery_metadata,
};

/// High-level MIRASET node orchestrating consensus, state execution, mempool, and storage.
pub struct MirasetNode<K: KVStore, N: Network + 'static> {
    pub replica: Replica<K>,
    pub mempool: Mempool,
    pub kv_store: K,
    pub network: N,
    pub commit_sender: broadcast::Sender<CommitEvent>,
    pub safety_halt: SafetyHalt,
    /// What transactions and receipts on this node are signed for (from recovery metadata).
    network_id: NetworkId,
    metrics: Arc<NodeMetrics>,
    block_budget: Arc<BlockBudget>,
    lifecycle: Arc<Lifecycle>,
    ready_max_commit_age: Duration,
}

/// Canonical genesis application entries (accounts, protocol parameters and epoch 0), in
/// deterministic order.
fn genesis_app_entries(
    initial_accounts: &[(&str, u64)],
    params: &ProtocolParams,
) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut entries: Vec<(Vec<u8>, Vec<u8>)> = initial_accounts
        .iter()
        .map(|(address, balance)| {
            let account = AccountState {
                balance: *balance,
                nonce: 0,
            };
            let value = account
                .to_bytes()
                .expect("Serialization of genesis account failed");
            (MirasetApp::account_key(address), value)
        })
        .collect();

    entries.push((
        MirasetApp::protocol_params_key(),
        params
            .to_bytes()
            .expect("Serialization of protocol parameters failed"),
    ));
    let initial_epoch = EpochInfo::new(0, 0, params.epoch_reward_budget);
    let epoch_bytes = initial_epoch
        .to_bytes()
        .expect("Serialization of genesis epoch failed");
    entries.push((MirasetApp::current_epoch_key(), epoch_bytes.clone()));
    entries.push((MirasetApp::epoch_key(initial_epoch.epoch_id), epoch_bytes));
    entries
}

fn genesis_commitment_of(entries: &[(Vec<u8>, Vec<u8>)]) -> [u8; 32] {
    let refs: Vec<(&[u8], &[u8])> = entries
        .iter()
        .map(|(k, v)| (k.as_slice(), v.as_slice()))
        .collect();
    compute_state_commitment(&refs)
}

/// Genesis state commitment recorded in recovery metadata for the given initial accounts. It
/// is one input of the network id (`network_id_for`).
pub fn genesis_state_commitment(initial_accounts: &[(&str, u64)]) -> [u8; 32] {
    genesis_state_commitment_with_params(initial_accounts, &ProtocolParams::default())
}

/// Genesis state commitment for a genesis with explicit protocol parameters.
pub fn genesis_state_commitment_with_params(
    initial_accounts: &[(&str, u64)],
    params: &ProtocolParams,
) -> [u8; 32] {
    genesis_commitment_of(&genesis_app_entries(initial_accounts, params))
}

/// The pacemaker epoch length is a genesis parameter (TODO 8.5.2 F2): refuse a configuration
/// that disagrees with the value committed in the store's genesis state.
fn check_epoch_length_matches_genesis<K: KVStore>(
    store: &K,
    epoch_length: u32,
) -> Result<(), String> {
    let raw = store.committed_app_state(&MirasetApp::protocol_params_key());
    let committed = ProtocolParams::from_stored(raw.as_deref())?;
    if committed.consensus_epoch_length != epoch_length {
        return Err(format!(
            "epoch_length {epoch_length} does not match genesis consensus_epoch_length {}",
            committed.consensus_epoch_length
        ));
    }
    Ok(())
}

/// Initialize genesis block tree storage with the given chain ID, validators, and initial accounts.
pub fn init_genesis_with_chain_id<K: KVStore>(
    kv_store: K,
    chain_id: u64,
    validators: &[(PqPublicKey, u64)],
    initial_accounts: &[(&str, u64)],
) {
    init_genesis_with_params(
        kv_store,
        chain_id,
        validators,
        initial_accounts,
        &ProtocolParams::default(),
    );
}

/// Salt of the in-process genesis helpers (`init_genesis*` without a salt): tests and the
/// single-process demo. A genesis file always carries its own non-zero salt (`GenesisConfig`).
pub const UNSALTED_GENESIS: [u8; 32] = [0; 32];

/// Network id of the network `init_genesis_salted` creates from these inputs.
pub fn network_id_for(
    chain_id: u64,
    salt: &[u8; 32],
    validators: &[(PqPublicKey, u64)],
    initial_accounts: &[(&str, u64)],
    params: &ProtocolParams,
) -> NetworkId {
    NetworkId::derive(
        chain_id,
        salt,
        validators,
        &genesis_state_commitment_with_params(initial_accounts, params),
    )
}

/// Initialize genesis storage with explicit protocol parameters (coordinators, governance,
/// price per token, epoch reward budget) and `UNSALTED_GENESIS`.
pub fn init_genesis_with_params<K: KVStore>(
    kv_store: K,
    chain_id: u64,
    validators: &[(PqPublicKey, u64)],
    initial_accounts: &[(&str, u64)],
    params: &ProtocolParams,
) {
    init_genesis_salted(
        kv_store,
        chain_id,
        &UNSALTED_GENESIS,
        validators,
        initial_accounts,
        params,
    );
}

/// Initialize genesis storage for the network named by `chain_id`, `salt`, the validators and
/// the genesis state; the network id goes into recovery metadata.
pub fn init_genesis_salted<K: KVStore>(
    mut kv_store: K,
    chain_id: u64,
    salt: &[u8; 32],
    validators: &[(PqPublicKey, u64)],
    initial_accounts: &[(&str, u64)],
    params: &ProtocolParams,
) {
    // Do not overwrite an already-initialized store
    if read_recovery_metadata(&kv_store).ok().flatten().is_some() {
        return;
    }

    let mut val_set = ValidatorSet::new();
    for (vk, power) in validators {
        val_set.put(vk, Power::new(*power));
    }

    let val_set_state = ValidatorSetState::new(val_set.clone(), val_set, None, true);

    let genesis_entries = genesis_app_entries(initial_accounts, params);
    let genesis_hash = genesis_commitment_of(&genesis_entries);
    let mut app_updates = AppStateUpdates::new();
    for (key, value) in genesis_entries {
        app_updates.insert(key, value);
    }
    app_updates.insert(MirasetApp::state_commitment_key(), genesis_hash.to_vec());

    Replica::initialize(kv_store.clone(), app_updates, val_set_state);

    let meta = RecoveryMetadata {
        schema_version: STORAGE_SCHEMA_VERSION,
        chain_id,
        genesis_hash,
        network_id: NetworkId::derive(chain_id, salt, validators, &genesis_hash),
    };
    write_recovery_metadata(&mut kv_store, &meta)
        .expect("failed to persist genesis recovery metadata");
}

/// Initialize genesis block tree storage with default devnet chain ID (1337).
pub fn init_genesis<K: KVStore>(
    kv_store: K,
    validators: &[(PqPublicKey, u64)],
    initial_accounts: &[(&str, u64)],
) {
    init_genesis_with_chain_id(kv_store, 1337, validators, initial_accounts);
}

impl<K: KVStore, N: Network + 'static> MirasetNode<K, N> {
    /// Initialize genesis block tree storage with the given validators and initial accounts.
    pub fn init_genesis(
        kv_store: K,
        validators: &[(PqPublicKey, u64)],
        initial_accounts: &[(&str, u64)],
    ) {
        init_genesis(kv_store, validators, initial_accounts);
    }

    /// Fallible node startup that validates `NodeConfig` and fail-closed storage recovery
    /// metadata before participating in consensus (PRD R05).
    pub fn try_start(
        config: NodeConfig,
        kv_store: K,
        network: N,
        mempool: Mempool,
    ) -> Result<Self, String> {
        config.validate().map_err(|e| e.to_string())?;
        let network_id =
            validate_recovery_state(&kv_store, config.chain_id, config.expected_network_id)?
                .network_id;
        check_epoch_length_matches_genesis(&kv_store, config.epoch_length)?;

        let safety_halt = config.safety_halt.clone();
        let metrics = Arc::new(NodeMetrics::default());
        let block_budget = Arc::new(BlockBudget::new());
        let app = MirasetApp::new(mempool.clone(), network_id)
            .with_empty_block_interval(config.effective_empty_block_interval())
            .with_min_block_interval(config.effective_min_block_interval())
            .with_block_budget(Arc::clone(&block_budget))
            .with_metrics(Arc::clone(&metrics));
        let budget_for_timeout = Arc::clone(&block_budget);
        let budget_for_commit = Arc::clone(&block_budget);
        let hs_config = config.to_hotstuff_config();

        let (commit_sender, _) = broadcast::channel(1024);
        let commit_tx = commit_sender.clone();
        let kv_for_event = kv_store.clone();
        let mempool_for_event = mempool.clone();
        let network_for_event = network_id;
        let metrics_for_event = Arc::clone(&metrics);
        let metrics_for_sync_start = Arc::clone(&metrics);
        let metrics_for_sync_end = Arc::clone(&metrics);
        let metrics_for_view = Arc::clone(&metrics);
        let metrics_for_timeout = Arc::clone(&metrics);
        let metrics_for_tc = Arc::clone(&metrics);
        let ready_max_commit_age = config.ready_max_commit_age;
        // Drops old block witnesses from the commit hook (`witness_pruning`); `None` keeps all.
        let pruner = config.witness_retention.map(|retention| {
            std::sync::Mutex::new(WitnessPruner::new(kv_store.clone(), retention))
        });

        let replica = ReplicaSpec::builder()
            .app(app)
            .network(network.clone())
            .kv_store(kv_store.clone())
            .configuration(hs_config)
            // Events reach handlers in publication order on one bus thread, so commits made
            // inside a sync session are seen between its start and end.
            .on_start_sync(move |_: &StartSyncEvent| metrics_for_sync_start.record_sync_start())
            .on_end_sync(move |event: &EndSyncEvent| {
                metrics_for_sync_end.record_sync_end(event.blocks_synced)
            })
            .on_start_view(move |event: &StartViewEvent| {
                view_trace::start_view(event);
                metrics_for_view.record_view_started();
                metrics_for_view.runtime().record_view(event.view.int());
            })
            .on_view_timeout(move |event: &ViewTimeoutEvent| {
                view_trace::view_timeout(event);
                let runtime = metrics_for_timeout.runtime();
                runtime.record_view_timeout();
                runtime.record_block_budget(budget_for_timeout.record_view_timeout());
            })
            .on_collect_tc(move |event: &CollectTCEvent| {
                view_trace::collect_tc(event);
                metrics_for_tc.runtime().record_timeout_certificate()
            })
            // Off unless `miraset_chain::view_trace=debug` (TODO 8.5.3 finding 36).
            .on_propose(view_trace::propose)
            .on_receive_proposal(view_trace::receive_proposal)
            .on_receive_phase_vote(view_trace::receive_phase_vote)
            .on_collect_pc(view_trace::collect_pc)
            .on_commit_block(move |event: &CommitBlockEvent| {
                // Timed before any work in this handler (I2); sync commits do not form intervals.
                metrics_for_event
                    .runtime()
                    .record_commit_time(Instant::now(), !metrics_for_event.is_syncing());
                metrics_for_event
                    .runtime()
                    .record_block_budget(budget_for_commit.record_commit());
                let block_hash_hex = hex::encode(event.block.bytes());
                let timestamp_secs = event
                    .timestamp
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);

                let camera = BlockTreeCamera::new(kv_for_event.clone());
                let snapshot = camera.snapshot();
                // The block is committed whatever its payload, so readiness sees it first.
                let height = match snapshot.block_height(&event.block) {
                    Ok(Some(height)) => Some(height.int()),
                    other => {
                        tracing::warn!(
                            block = %block_hash_hex,
                            "committed block height unreadable ({other:?}); recorded without height"
                        );
                        None
                    }
                };
                metrics_for_event.record_commit(height);
                // Only publish finalized CommitEvent after verifying the block is durably
                // readable from the block tree snapshot.
                let (tx_count, receipt_count) = match snapshot.block_data(&event.block) {
                    Ok(Some(data)) if !data.vec().is_empty() => {
                        let datum = &data.vec()[0];
                        match BlockPayload::from_bytes(datum.bytes()) {
                            Ok(payload) => {
                                // Every node commits every block, so this also clears copies
                                // of a nonce or task that were admitted on this node but
                                // committed through another one.
                                for tx in &payload.transactions {
                                    mempool_for_event.prune_sender_up_to_nonce(
                                        &tx.sender,
                                        tx.nonce.saturating_add(1),
                                    );
                                    if is_rotation(tx)
                                        && let Some(raw) = snapshot.committed_app_state(
                                            &MirasetApp::public_key_key(&tx.sender),
                                        )
                                        && let Ok(key) = PqPublicKey::from_bytes(&raw)
                                    {
                                        mempool_for_event.drop_unauthorized(
                                            &tx.sender,
                                            network_for_event,
                                            &key,
                                        );
                                    }
                                }
                                for receipt in &payload.compute_receipts {
                                    mempool_for_event.remove_receipt(&receipt.task_id);
                                }
                                metrics_for_event.runtime().record_block(
                                    payload.transactions.len(),
                                    payload.compute_receipts.len(),
                                    // Body and witness: the bytes the block carried.
                                    data.vec().iter().map(|d| d.bytes().len()).sum(),
                                );
                                (payload.transactions.len(), payload.compute_receipts.len())
                            }
                            Err(_) => {
                                metrics_for_event.runtime().record_unreadable_block();
                                return;
                            }
                        }
                    }
                    Ok(Some(_)) => {
                        metrics_for_event.runtime().record_block(0, 0, 0);
                        (0, 0)
                    }
                    _ => {
                        metrics_for_event.runtime().record_unreadable_block();
                        return;
                    }
                };

                let _ = commit_tx.send(CommitEvent {
                    block_hash: block_hash_hex,
                    timestamp_secs,
                    tx_count,
                    receipt_count,
                    height,
                });
                // Housekeeping after the event is out. Only this handler takes the lock.
                if let Some(pruner) = &pruner {
                    match pruner.lock() {
                        Ok(mut pruner) => {
                            pruner.on_commit(Instant::now());
                        }
                        Err(_) => tracing::error!("witness pruner lock poisoned; pruning stopped"),
                    }
                }
            })
            .build()
            .start();

        Ok(Self {
            replica,
            mempool,
            kv_store,
            network,
            commit_sender,
            safety_halt,
            network_id,
            metrics,
            block_budget,
            lifecycle: Arc::new(Lifecycle::default()),
            ready_max_commit_age,
        })
    }

    /// Start a new MIRASET replica node after fail-closed recovery validation.
    pub fn start(config: NodeConfig, kv_store: K, network: N, mempool: Mempool) -> Self {
        Self::try_start(config, kv_store, network, mempool)
            .expect("node startup failed recovery or config validation")
    }

    /// Consensus safety halt shared with the guarded network and chain store.
    pub fn safety_halt(&self) -> &SafetyHalt {
        &self.safety_halt
    }

    /// Process metrics (TODO 8.4.4).
    /// The network id transactions and receipts for this node must be signed for.
    pub fn network_id(&self) -> NetworkId {
        self.network_id
    }

    pub fn metrics(&self) -> &Arc<NodeMetrics> {
        &self.metrics
    }

    /// Adaptive payload budget for the blocks this node proposes (TODO 8.5.3). Updated by the
    /// view-timeout and commit handlers.
    pub fn block_budget(&self) -> &Arc<BlockBudget> {
        &self.block_budget
    }

    /// Drain state shared by admission, probes and shutdown (TODO 8.4.4).
    pub fn lifecycle(&self) -> &Lifecycle {
        &self.lifecycle
    }

    /// Readiness to finalize: no safety halt, not draining, not syncing, and a recent commit
    /// through consensus.
    pub fn readiness(&self) -> Result<(), NotReadyReason> {
        evaluate_readiness(ReadinessInput {
            halted: self.safety_halt.is_halted(),
            draining: self.lifecycle.is_draining(),
            syncing: self.metrics.is_syncing(),
            last_commit_age: self.metrics.last_consensus_commit_age(),
            max_commit_age: self.ready_max_commit_age,
        })
    }

    /// How fresh reads from this node's committed state are: the time since its last commit
    /// through consensus (absent since start or since a block-sync session began) and, if the
    /// node may be behind the chain, why — halted, syncing, or no consensus commit recently.
    /// Commits made by block sync do not count: until the node commits through consensus again
    /// it cannot tell that it has reached the tip. The age is read once, so both answers agree.
    pub fn freshness(&self) -> (Option<Duration>, Option<NotReadyReason>) {
        let age = self.metrics.last_consensus_commit_age();
        let stale = evaluate_readiness(ReadinessInput {
            halted: self.safety_halt.is_halted(),
            draining: false,
            syncing: self.metrics.is_syncing(),
            last_commit_age: age,
            max_commit_age: self.ready_max_commit_age,
        })
        .err();
        (age, stale)
    }

    /// Metrics in Prometheus text format, with gauges sampled now.
    pub fn render_metrics(&self) -> String {
        self.metrics.render(ScrapeState {
            mempool_pending_txs: self.mempool.tx_count(),
            mempool_pending_receipts: self.mempool.receipt_count(),
            halted: self.safety_halt.is_halted(),
            draining: self.lifecycle.is_draining(),
            ready: self.readiness().is_ok(),
        })
    }

    /// Subscribe to committed block events.
    pub fn subscribe_commits(&self) -> broadcast::Receiver<CommitEvent> {
        self.commit_sender.subscribe()
    }

    /// Returns a reference to the node's mempool.
    pub fn mempool(&self) -> &Mempool {
        &self.mempool
    }

    /// Returns a camera into the block tree for state queries.
    pub fn block_tree_camera(&self) -> &BlockTreeCamera<K> {
        self.replica.block_tree_camera()
    }

    /// Read an account state from the committed state.
    pub fn get_account(&self, address: &str) -> Option<AccountState> {
        let snapshot = self.block_tree_camera().snapshot();
        let raw = snapshot.committed_app_state(&MirasetApp::account_key(address))?;
        AccountState::from_bytes(&raw).ok()
    }

    /// The public key registered for `address` in the committed state.
    pub fn registered_key(&self, address: &str) -> Option<crate::crypto::PqPublicKey> {
        let snapshot = self.block_tree_camera().snapshot();
        let raw = snapshot.committed_app_state(&MirasetApp::public_key_key(address))?;
        crate::crypto::PqPublicKey::from_bytes(&raw).ok()
    }

    /// Read a registered worker's state from the committed state.
    /// Remaining amount `coordinator` may charge `client` through receipts (committed).
    pub fn allowance(&self, client: &str, coordinator: &str) -> u64 {
        let snapshot = self.block_tree_camera().snapshot();
        snapshot
            .committed_app_state(&MirasetApp::allowance_key(client, coordinator))
            .and_then(|raw| raw.try_into().ok().map(u64::from_be_bytes))
            .unwrap_or(0)
    }

    /// Timestamp (Unix ms) of the highest committed block; 0 before the first.
    pub fn committed_time_ms(&self) -> u64 {
        let snapshot = self.block_tree_camera().snapshot();
        snapshot
            .committed_app_state(&MirasetApp::chain_time_key())
            .and_then(|raw| raw.try_into().ok().map(u64::from_be_bytes))
            .unwrap_or(0)
    }

    /// Whether the current epoch may close now ([`Self::closable_epoch`]).
    pub fn epoch_may_close(&self) -> bool {
        self.closable_epoch().is_some()
    }

    /// The current epoch, if a close would apply now: it has lasted `epoch_seconds`, every
    /// submitted receipt has left its challenge window (SOW §8), and the previous epoch has
    /// settled.
    pub fn closable_epoch(&self) -> Option<u64> {
        let epoch = self.get_current_epoch()?;
        let closable_at = epoch.closable_at(self.protocol_params().epoch_seconds)?;
        let settling = self
            .block_tree_camera()
            .snapshot()
            .committed_app_state(&MirasetApp::closing_epoch_key())
            .is_some();
        (!settling && self.committed_time_ms() / 1000 >= closable_at).then_some(epoch.epoch_id)
    }

    /// Genesis protocol parameters from committed state (defaults if absent). Unreadable ones
    /// were refused at startup; after disk corruption at run time they are logged, then
    /// defaults.
    pub fn protocol_params(&self) -> ProtocolParams {
        let snapshot = self.block_tree_camera().snapshot();
        let raw = snapshot.committed_app_state(&MirasetApp::protocol_params_key());
        ProtocolParams::from_stored(raw.as_deref())
            .unwrap_or_else(crate::core::types::default_params_after_corruption)
    }

    pub fn get_worker(&self, worker_id: &str) -> Option<WorkerInfo> {
        let snapshot = self.block_tree_camera().snapshot();
        let raw = snapshot.committed_app_state(&MirasetApp::worker_key(worker_id))?;
        WorkerInfo::from_bytes(&raw).ok()
    }

    /// Recent slash records of a worker from one committed snapshot, oldest first (at most
    /// `MAX_SLASH_HISTORY`); empty when it was never slashed, `Ok(None)` when no such worker
    /// exists, `Err` when the stored history does not decode (never shown as empty).
    pub fn get_worker_slashes(
        &self,
        worker_id: &str,
    ) -> Result<Option<Vec<SlashRecord>>, serde_json::Error> {
        let snapshot = self.block_tree_camera().snapshot();
        if snapshot
            .committed_app_state(&MirasetApp::worker_key(worker_id))
            .is_none()
        {
            return Ok(None);
        }
        match snapshot.committed_app_state(&MirasetApp::slash_history_key(worker_id)) {
            Some(raw) => serde_json::from_slice(&raw).map(Some),
            None => Ok(Some(Vec::new())),
        }
    }

    /// Read the currently active accounting epoch from the committed state.
    pub fn get_current_epoch(&self) -> Option<EpochInfo> {
        let snapshot = self.block_tree_camera().snapshot();
        let raw = snapshot.committed_app_state(&MirasetApp::current_epoch_key())?;
        EpochInfo::from_bytes(&raw).ok()
    }

    /// Read a specific historical or active epoch from the committed state, with the reward of
    /// each worker it paid.
    pub fn get_epoch(&self, epoch_id: u64) -> Option<EpochInfo> {
        let snapshot = self.block_tree_camera().snapshot();
        let raw = snapshot.committed_app_state(&MirasetApp::epoch_key(epoch_id))?;
        let mut epoch = EpochInfo::from_bytes(&raw).ok()?;
        if let Some(distribution) = &mut epoch.distribution {
            let index_key = MirasetApp::epoch_workers_key(epoch_id);
            let workers = MirasetApp::stored_u64(snapshot.committed_app_state(&index_key));
            distribution.worker_rewards = (0..workers)
                .map(|seq| MirasetApp::index_entry_key(&index_key, seq))
                .filter_map(|key| snapshot.committed_app_state(&key))
                .filter_map(|entry| MirasetApp::parse_worker_reward(&entry))
                .collect();
        }
        Some(epoch)
    }

    /// Prepaid escrow for `job_id`, if the client locked one.
    pub fn get_escrow(&self, job_id: &str) -> Option<JobEscrow> {
        let snapshot = self.block_tree_camera().snapshot();
        let raw = snapshot.committed_app_state(&MirasetApp::escrow_key(job_id))?;
        JobEscrow::from_bytes(&raw).ok()
    }

    /// Whether a task has been anchored, challenged, settled, or refunded.
    pub fn has_task(&self, task_id: &str) -> bool {
        let snapshot = self.block_tree_camera().snapshot();
        snapshot
            .committed_app_state(&MirasetApp::task_key(task_id))
            .is_some()
    }

    /// Check if a compute task has been settled on-chain (paid at finalization).
    pub fn is_task_settled(&self, task_id: &str) -> bool {
        self.task_status(task_id).as_deref() == Some("settled")
    }

    /// Committed task lifecycle status: `submitted`, `challenged`, `settled`, or `refunded`.
    pub fn task_status(&self, task_id: &str) -> Option<String> {
        let snapshot = self.block_tree_camera().snapshot();
        let raw = snapshot.committed_app_state(&MirasetApp::task_key(task_id))?;
        String::from_utf8(raw).ok()
    }

    /// Read the hash of the highest committed block.
    pub fn highest_committed_block(&self) -> Option<CryptoHash> {
        self.block_tree_camera()
            .snapshot()
            .highest_committed_block()
            .ok()
            .flatten()
    }

    /// Height of the highest committed block, if any block has been committed.
    pub fn highest_committed_height(&self) -> Option<u64> {
        self.highest_committed().map(|(_, height)| height)
    }

    /// Hash and height of the highest committed block, read from one snapshot so the two
    /// always describe the same block.
    pub fn highest_committed(&self) -> Option<(CryptoHash, u64)> {
        let snapshot = self.block_tree_camera().snapshot();
        let hash = snapshot.highest_committed_block().ok().flatten()?;
        let height = snapshot.block_height(&hash).ok().flatten()?.int();
        Some((hash, height))
    }

    /// Hash of the committed block at `height`; `None` above the highest committed height.
    pub fn committed_block_at_height(&self, height: u64) -> Option<CryptoHash> {
        if height > self.highest_committed_height()? {
            return None;
        }
        self.block_tree_camera()
            .snapshot()
            .block_at_height(BlockHeight::new(height))
            .ok()
            .flatten()
    }

    /// Hash and contents of the committed block at `height`: `Ok(None)` above the highest
    /// committed height, `Err` when the committed block's data cannot be read or decoded (a
    /// store fault: committed payloads were validated).
    pub fn committed_block_contents(
        &self,
        height: u64,
    ) -> Result<Option<(CryptoHash, BlockContents)>, String> {
        let Some(hash) = self.committed_block_at_height(height) else {
            return Ok(None);
        };
        let data = self
            .block_tree_camera()
            .snapshot()
            .block_data(&hash)
            .map_err(|e| format!("block data unreadable: {e:?}"))?;
        let first = data
            .as_ref()
            .and_then(|data| data.vec().first())
            .map(|datum| datum.bytes().as_slice());
        let contents = BlockContents::from_block_data(first)
            .ok_or_else(|| "committed block payload does not decode".to_string())?;
        Ok(Some((hash, contents)))
    }

    /// Check a transaction against committed state, then admit it to the local mempool.
    pub fn submit_transaction(&self, tx: Transaction) -> Result<(), AdmissionError> {
        self.admit(AdmissionKind::Transaction, || {
            if self.mempool.contains_tx(&tx.sender, tx.nonce) {
                return Err(AdmissionError::Duplicate);
            }
            let committed = self.get_account(&tx.sender).unwrap_or(AccountState {
                balance: 0,
                nonce: 0,
            });
            let next_nonce = self
                .mempool
                .last_pending_nonce(&tx.sender)
                .and_then(|last| last.checked_add(1))
                .map_or(committed.nonce, |next| next.max(committed.nonce));
            let params = self.protocol_params();
            admission::check_protocol_fee(&tx, &params)?;
            let min_fee = self.mempool.limits().min_fee;
            let registered = self.registered_key(&tx.sender);
            admission::check_transaction(
                &tx,
                &committed,
                next_nonce,
                min_fee,
                self.network_id,
                registered.as_ref(),
            )?;
            admission::check_system_transaction(
                &tx,
                &params,
                self.closable_epoch(),
                self.network_id,
                registered.as_ref(),
            )?;
            let (sender, nonce) = (tx.sender.clone(), tx.nonce);
            let digest = tx.verified_digest(self.network_id, registered.as_ref());
            self.mempool.insert_tx(tx)?;
            // Its signature verified above and it is now pooled: block production and
            // validation on this node skip it (`mempool::signature_cache`). Recorded only once
            // pooled, so refused submissions cannot churn the cache. `digest` was taken for
            // `self.network_id` and `registered`, the id and key the signature was verified
            // for: keep them the same.
            self.mempool.signature_cache().insert_verified(digest);
            // A block may have committed this nonce between the check and the insert, after the
            // commit hook pruned the pool; do not leave a stale transaction behind.
            if self.get_account(&sender).is_some_and(|a| a.nonce > nonce) {
                self.mempool
                    .prune_sender_up_to_nonce(&sender, nonce.saturating_add(1));
                return Err(AdmissionError::Replay("nonce already used"));
            }
            Ok(())
        })
    }

    /// Check a compute receipt against committed state, then admit it to the local mempool.
    pub fn submit_receipt(&self, receipt: ComputeReceipt) -> Result<(), AdmissionError> {
        self.admit(AdmissionKind::Receipt, || {
            if self.mempool.contains_receipt(&receipt.task_id) {
                return Err(AdmissionError::Duplicate);
            }
            let params = self.protocol_params();
            let worker = self.get_worker(&receipt.worker_id);
            let worker_key = worker
                .as_ref()
                .and_then(|w| self.registered_key(&w.owner_address));
            let committed_escrow = self.get_escrow(&receipt.task_id);
            let epoch = self
                .get_current_epoch()
                .ok_or(AdmissionError::Invalid("no current epoch"))?;
            let pending_escrow = committed_escrow.is_none().then(|| {
                self.mempool
                    .pending_escrow(&receipt.client_address, &receipt.task_id)
                    // A pending escrow is locked in the epoch that commits it.
                    .map(|escrow| JobEscrow {
                        epoch_id: epoch.epoch_id,
                        ..escrow
                    })
            });
            let escrow = committed_escrow
                .as_ref()
                .or(pending_escrow.as_ref().and_then(|e| e.as_ref()));
            // Wall clock, not only the last committed block: a receipt is built before the
            // block that anchors it. Execution still rejects one dated after its block.
            let now_secs = self.committed_time_ms() / 1000;
            let wall = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let ctx = admission::ReceiptContext {
                network: self.network_id,
                params: &params,
                task_known: self.has_task(&receipt.task_id),
                worker: worker.as_ref(),
                escrow,
                worker_key: worker_key.as_ref(),
                epoch: &epoch,
                now_secs: now_secs.max(wall),
            };
            admission::check_receipt(&receipt, &ctx)?;
            // Both signatures verified above, against these keys: block production and
            // validation on this node skip them. Recorded only once pooled, as for transactions.
            let verified = params
                .coordinator_key(&receipt.coordinator)
                .zip(worker_key.as_ref())
                .and_then(|(coordinator, worker)| {
                    receipt.verified_digest(self.network_id, &coordinator, worker)
                });
            let task_id = receipt.task_id.clone();
            self.mempool.insert_receipt(receipt)?;
            self.mempool.signature_cache().insert_verified(verified);
            // Same race as for transactions: the task may have been anchored meanwhile.
            if self.has_task(&task_id) {
                self.mempool.remove_receipt(&task_id);
                return Err(AdmissionError::Replay("task already submitted"));
            }
            Ok(())
        })
    }

    /// Refuse while draining, otherwise check and insert; count the outcome.
    fn admit(
        &self,
        kind: AdmissionKind,
        check_and_insert: impl FnOnce() -> Result<(), AdmissionError>,
    ) -> Result<(), AdmissionError> {
        let outcome = if self.lifecycle.is_draining() {
            Err(AdmissionError::Draining)
        } else {
            check_and_insert()
        };
        match outcome {
            Ok(()) => self.metrics.record_admitted(kind),
            Err(err) => self
                .metrics
                .record_rejected(kind, AdmissionReject::from(err)),
        }
        outcome
    }
}
