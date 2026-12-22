use crate::core::types::{
    AccountState, BlockPayload, ComputeReceipt, EpochInfo, NetworkId, ProtocolParams, Transaction,
    WorkerInfo,
};
use crate::crypto::PqPublicKey;
use crate::mempool::{Mempool, ReceiptVerdict, TxVerdict};
use hotstuff_rs::app::{
    App, ProduceBlockRequest, ProduceBlockResponse, ValidateBlockRequest, ValidateBlockResponse,
};
use hotstuff_rs::block_tree::pluggables::KVStore;
use hotstuff_rs::types::data_types::{CryptoHash, Data, Datum};
use hotstuff_rs::types::update_sets::AppStateUpdates;

pub mod block_budget;
#[cfg(test)]
mod epoch_close_tests;
mod execution;
mod heartbeat;
mod settlement;
#[cfg(test)]
mod settlement_tests;
mod signatures;
use crate::observability::ValidationPhases;
use execution::BlockExecution;
use signatures::SignatureCheck;

/// Largest block payload, in canonical bytes (owner decision 2026-11-13: 8 MiB). Leaders fill
/// blocks up to it and validators refuse anything larger, before decoding it.
pub const MAX_BLOCK_BYTES: usize = 8 * 1024 * 1024;
/// Payload room transactions may not use, so compute receipts still fit when transactions
/// alone could fill the block. Receipts may use whatever transactions leave.
pub const RECEIPT_RESERVED_BYTES: usize = 1024 * 1024;
// A shrunk block budget keeps the receipt share as `budget / (MAX / RESERVED)`.
const _: () = assert!(
    RECEIPT_RESERVED_BYTES > 0
        && MAX_BLOCK_BYTES.is_multiple_of(RECEIPT_RESERVED_BYTES)
        && MAX_BLOCK_BYTES / RECEIPT_RESERVED_BYTES > 1
);
/// System calls (allowance, worker registry, epoch manager) a leader tries per block. Each try
/// copies the block's state so far (see `BlockExecution::try_transaction`), so this bounds
/// block production time; transfers and receipts are not limited by count.
const MAX_SYSTEM_CALLS_PER_BLOCK: usize = 256;
/// Canonical block bytes with no transactions or receipts: the empty body and the empty witness.
const EMPTY_PAYLOAD_BYTES: usize =
    crate::core::types::EMPTY_BODY_BYTES + crate::core::types::EMPTY_WITNESS_BYTES;
/// Length prefix of each item in the canonical body, and of each signature in the witness.
const ITEM_PREFIX_BYTES: usize = 4;
/// How far a proposed block's timestamp may run ahead of a validator's clock. Validators need
/// clocks synchronised well within this (NTP); a larger skew makes a validator refuse honest
/// proposals.
pub const MAX_FUTURE_DRIFT_MS: u64 = 10_000;
/// How far a proposed block's timestamp may lag a validator's clock. Bounds how long a leader
/// can hold chain time back (stamping parent + 1) and makes the first block carry real time,
/// so epoch timing follows the wall clock. Larger than the future bound to absorb proposal
/// delays and view timeouts.
pub const MAX_PAST_DRIFT_MS: u64 = 60_000;

/// Whether a proposal's timestamp is acceptable against this validator's clock (live proposals
/// only; block sync accepts history). Monotonicity against the parent is checked by execution.
pub fn timestamp_near_clock(timestamp_ms: u64, clock_ms: u64) -> bool {
    timestamp_ms <= clock_ms.saturating_add(MAX_FUTURE_DRIFT_MS)
        && timestamp_ms >= clock_ms.saturating_sub(MAX_PAST_DRIFT_MS)
}

/// How a block reaches validation.
#[derive(Clone, Copy, Debug)]
enum Validation {
    /// A live proposal: it must carry its witness, and its timestamp must be near `clock_ms`.
    Live { clock_ms: u64 },
    /// Block sync: history, checked against its parent's time only, and possibly without its
    /// witness (validators drop old witnesses; `node::witness_pruning`).
    Sync,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Candidates that fail execution before block production stops trying more of a kind.
const MAX_FAILED_CANDIDATES: usize = 256;

/// Application state machine implementing `hotstuff_rs::app::App`.
pub struct MirasetApp {
    mempool: Mempool,
    /// The network transactions and receipts are signed for (their signing bytes carry it).
    network: NetworkId,
    /// Block production and validation timings, when the node exports metrics.
    metrics: Option<std::sync::Arc<crate::observability::NodeMetrics>>,
    empty_block_interval: std::time::Duration,
    min_block_interval: std::time::Duration,
    /// Payload bytes the next proposed block may use (adaptive, see `block_budget.rs`).
    budget: std::sync::Arc<block_budget::BlockBudget>,
}

impl MirasetApp {
    pub fn new(mempool: Mempool, network: NetworkId) -> Self {
        Self {
            mempool,
            network,
            metrics: None,
            empty_block_interval: std::time::Duration::ZERO,
            min_block_interval: std::time::Duration::ZERO,
            budget: std::sync::Arc::new(block_budget::BlockBudget::new()),
        }
    }

    /// Share an adaptive block budget with the consensus event handlers, which shrink it while
    /// views keep timing out and grow it as blocks commit. Without it the leader always fills
    /// blocks up to `MAX_BLOCK_BYTES`.
    pub fn with_block_budget(mut self, budget: std::sync::Arc<block_budget::BlockBudget>) -> Self {
        self.budget = budget;
        self
    }

    /// Propose an empty block at most once per `interval` of block time (zero: every view).
    /// See `chain_app/heartbeat.rs`. The leader waits inside `produce_block` for up to
    /// `interval`, so callers must keep it well below the view time; the node passes
    /// `NodeConfig::effective_empty_block_interval` (at most half of `max_view_time`).
    pub fn with_empty_block_interval(mut self, interval: std::time::Duration) -> Self {
        self.empty_block_interval = interval;
        self
    }

    /// Propose any block (empty or not) at most once per `interval` of block time; zero turns
    /// the limit off. Same view-time bound as [`Self::with_empty_block_interval`].
    pub fn with_min_block_interval(mut self, interval: std::time::Duration) -> Self {
        self.min_block_interval = interval;
        self
    }

    /// Record block production and validation timings in `metrics`.
    pub fn with_metrics(
        mut self,
        metrics: std::sync::Arc<crate::observability::NodeMetrics>,
    ) -> Self {
        self.metrics = Some(metrics);
        self
    }

    pub fn mempool(&self) -> &Mempool {
        &self.mempool
    }

    /// Helper key prefixes for on-chain state trie/storage.
    pub fn account_key(address: &str) -> Vec<u8> {
        let mut key = b"acc:".to_vec();
        key.extend_from_slice(address.as_bytes());
        key
    }

    /// State key of the public key registered for `address` (raw tagged bytes; written by the
    /// first transaction that carries it, overwritten by `system:rotate_key`; vault ADR-0021).
    pub fn public_key_key(address: &str) -> Vec<u8> {
        let mut key = b"pk:".to_vec();
        key.extend_from_slice(address.as_bytes());
        key
    }

    /// The public key registered for `address`, if any.
    pub(crate) fn read_public_key<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
        address: &str,
    ) -> Option<PqPublicKey> {
        tree.app_state(&Self::public_key_key(address))
            .and_then(|bytes| PqPublicKey::from_bytes(&bytes).ok())
    }

    pub fn worker_key(worker_id: &str) -> Vec<u8> {
        let mut key = b"worker:".to_vec();
        key.extend_from_slice(worker_id.as_bytes());
        key
    }

    /// Recent slash records of one worker (`Vec<SlashRecord>`, oldest first).
    pub fn slash_history_key(worker_id: &str) -> Vec<u8> {
        let mut key = b"slashes:".to_vec();
        key.extend_from_slice(worker_id.as_bytes());
        key
    }

    pub fn task_key(task_id: &str) -> Vec<u8> {
        let mut key = b"task:".to_vec();
        key.extend_from_slice(task_id.as_bytes());
        key
    }

    pub fn worker_index_key(worker_id: &str) -> Vec<u8> {
        let mut key = b"workers:idx:".to_vec();
        key.extend_from_slice(worker_id.as_bytes());
        key
    }

    /// Timestamp (Unix ms) of the latest block on this branch (TODO 8.5.1).
    pub fn chain_time_key() -> Vec<u8> {
        b"chain:time_ms".to_vec()
    }

    pub fn read_chain_time_ms<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
    ) -> u64 {
        tree.app_state(&Self::chain_time_key())
            .and_then(|bytes| bytes.try_into().ok().map(u64::from_be_bytes))
            .unwrap_or(0)
    }

    /// Remaining amount `coordinator` may charge `client` (TODO 8.5.1).
    pub fn allowance_key(client: &str, coordinator: &str) -> Vec<u8> {
        format!("allowance:{client}:{}", coordinator.to_ascii_lowercase()).into_bytes()
    }

    pub fn escrow_key(job_id: &str) -> Vec<u8> {
        let mut key = b"escrow:".to_vec();
        key.extend_from_slice(job_id.as_bytes());
        key
    }

    pub fn job_key(task_id: &str) -> Vec<u8> {
        let mut key = b"job:".to_vec();
        key.extend_from_slice(task_id.as_bytes());
        key
    }

    // Per-epoch indexes. The key below holds the number of entries (8 bytes, big-endian) and
    // `index_entry_key` each entry, so adding one costs the same at any size of the epoch.

    /// The epoch's tasks: the job id of every escrow locked in it, in order.
    pub fn epoch_escrows_key(epoch_id: u64) -> Vec<u8> {
        Self::epoch_index_key(b"escrows:epoch:", epoch_id)
    }

    /// The workers whose tasks settled for the epoch, each with its reward
    /// ([`Self::worker_reward_entry`]). Kept as the record of what the epoch paid.
    pub fn epoch_workers_key(epoch_id: u64) -> Vec<u8> {
        Self::epoch_index_key(b"rewards:epoch:", epoch_id)
    }

    /// The workers that began to unbond in the epoch.
    pub fn epoch_unbonds_key(epoch_id: u64) -> Vec<u8> {
        Self::epoch_index_key(b"unbonds:epoch:", epoch_id)
    }

    fn epoch_index_key(prefix: &[u8], epoch_id: u64) -> Vec<u8> {
        [prefix, &epoch_id.to_be_bytes()[..]].concat()
    }

    /// Entry `seq` of the per-epoch index stored under `index_key`.
    pub fn index_entry_key(index_key: &[u8], seq: u64) -> Vec<u8> {
        [index_key, &seq.to_be_bytes()[..]].concat()
    }

    /// A stored counter (8 bytes, big-endian); zero when absent.
    pub(crate) fn stored_u64(raw: Option<Vec<u8>>) -> u64 {
        raw.and_then(|bytes| bytes.try_into().ok())
            .map_or(0, u64::from_be_bytes)
    }

    /// An entry of [`Self::epoch_workers_key`]: the reward (8 bytes, big-endian), then the id.
    pub(crate) fn worker_reward_entry(worker_id: &str, reward: u64) -> Vec<u8> {
        [&reward.to_be_bytes()[..], worker_id.as_bytes()].concat()
    }

    /// The worker id and reward of a [`Self::worker_reward_entry`].
    pub(crate) fn parse_worker_reward(entry: &[u8]) -> Option<(String, u64)> {
        let (reward, id) = entry.split_first_chunk::<8>()?;
        let id = String::from_utf8(id.to_vec()).ok()?;
        Some((id, u64::from_be_bytes(*reward)))
    }

    pub fn read_allowance<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
        client: &str,
        coordinator: &str,
    ) -> u64 {
        tree.app_state(&Self::allowance_key(client, coordinator))
            .and_then(|bytes| bytes.try_into().ok().map(u64::from_be_bytes))
            .unwrap_or(0)
    }

    /// Genesis protocol parameters (TODO 8.5.1).
    pub fn protocol_params_key() -> Vec<u8> {
        b"params:protocol".to_vec()
    }

    /// Protocol parameters from state; defaults (no coordinators, no governance) if absent.
    /// Unreadable parameters are refused at startup (`MirasetNode::try_start`), so here they
    /// can only follow disk corruption at run time: logged, then defaults.
    pub fn read_protocol_params<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
    ) -> ProtocolParams {
        let raw = tree.app_state(&Self::protocol_params_key());
        ProtocolParams::from_stored(raw.as_deref())
            .unwrap_or_else(crate::core::types::default_params_after_corruption)
    }

    pub fn current_epoch_key() -> Vec<u8> {
        b"epoch:current".to_vec()
    }

    /// Rewards minted since genesis (8 bytes, big-endian; absent for none).
    pub fn emission_key() -> Vec<u8> {
        b"emission:minted".to_vec()
    }

    /// Id of the epoch whose records are being settled (8 bytes, big-endian); absent otherwise.
    pub fn closing_epoch_key() -> Vec<u8> {
        b"epoch:closing".to_vec()
    }

    /// The epoch being settled, if any (`chain_app/settlement.rs`).
    fn read_closing_epoch<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
    ) -> Option<EpochInfo> {
        let id = tree.app_state(&Self::closing_epoch_key())?;
        Self::read_epoch(tree, u64::from_be_bytes(id.try_into().ok()?))
    }

    pub fn epoch_key(epoch_id: u64) -> Vec<u8> {
        let mut key = b"epoch:info:".to_vec();
        key.extend_from_slice(&epoch_id.to_be_bytes());
        key
    }

    /// Read account state from block tree view or default to 0.
    fn read_account<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
        address: &str,
    ) -> AccountState {
        let key = Self::account_key(address);
        tree.app_state(&key)
            .and_then(|bytes| serde_json::from_slice::<AccountState>(&bytes).ok())
            .unwrap_or_default()
    }

    /// Read worker state from block tree view.
    fn read_worker<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
        worker_id: &str,
    ) -> Option<WorkerInfo> {
        let key = Self::worker_key(worker_id);
        tree.app_state(&key)
            .and_then(|bytes| serde_json::from_slice::<WorkerInfo>(&bytes).ok())
    }

    /// Read an epoch state from block tree view.
    pub fn read_epoch<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
        epoch_id: u64,
    ) -> Option<EpochInfo> {
        let key = Self::epoch_key(epoch_id);
        tree.app_state(&key)
            .and_then(|bytes| serde_json::from_slice::<EpochInfo>(&bytes).ok())
    }

    /// Read the currently active epoch from block tree view.
    pub fn read_current_epoch<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
    ) -> EpochInfo {
        let key = Self::current_epoch_key();
        tree.app_state(&key)
            .and_then(|bytes| serde_json::from_slice::<EpochInfo>(&bytes).ok())
            .unwrap_or_else(|| EpochInfo::new(0, 0, 100_000))
    }

    /// Pure state transition for one transaction against its sender's current account:
    /// verifies the sender's signature, enforces strict nonce sequencing (rejects replays
    /// and out-of-order submissions), and checks funds using checked arithmetic.
    /// Returns the updated sender account or a rejection reason; never mutates `sender_acc` in place.
    /// Execution checks signatures through `BlockExecution` (in parallel where it can); this
    /// combined form remains for the unit tests of the sender rules.
    #[cfg(test)]
    fn apply_transaction_to_sender(
        tx: &Transaction,
        sender_acc: &AccountState,
    ) -> Result<AccountState, &'static str> {
        tx.verify_signature(TEST_NETWORK, None)?;
        Self::apply_signed_transaction_to_sender(tx, sender_acc)
    }

    /// [`Self::apply_transaction_to_sender`] for a transaction whose signature was already
    /// verified (`chain_app/signatures.rs`).
    fn apply_signed_transaction_to_sender(
        tx: &Transaction,
        sender_acc: &AccountState,
    ) -> Result<AccountState, &'static str> {
        // One key, one account: the sender address is the key in lowercase hex (TODO 8.5.1;
        // signature checks accept either case).
        if tx.sender.bytes().any(|b| b.is_ascii_uppercase()) {
            return Err("sender must be lowercase hex");
        }

        if tx.nonce != sender_acc.nonce {
            return Err("transaction nonce does not match expected account nonce");
        }

        let required = tx
            .amount
            .checked_add(tx.fee)
            .ok_or("transaction amount + fee overflow")?;
        let next_balance = sender_acc
            .balance
            .checked_sub(required)
            .ok_or("insufficient funds")?;
        let next_nonce = sender_acc
            .nonce
            .checked_add(1)
            .ok_or("account nonce overflow")?;

        Ok(AccountState {
            balance: next_balance,
            nonce: next_nonce,
        })
    }

    pub fn state_commitment_key() -> Vec<u8> {
        b"state:commitment_root".to_vec()
    }

    /// Process payload against block tree view to compute deterministic state updates
    /// and the resulting domain-separated state commitment root (PRD R04). Any invalid
    /// transaction or receipt rejects the whole payload.
    fn compute_state_updates_with_commitment<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
        payload: &BlockPayload,
        network: NetworkId,
    ) -> Option<(AppStateUpdates, [u8; 32])> {
        // Only used where no cache is at hand (empty blocks, tests): nothing to skip.
        let no_cache = crate::mempool::SignatureCache::with_capacity(1);
        Self::execute_payload(
            tree,
            payload,
            &mut ValidationPhases::default(),
            &no_cache,
            network,
        )
    }

    /// Execute `payload` as validators do, recording how long each phase took in `phases`.
    fn execute_payload<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
        payload: &BlockPayload,
        phases: &mut ValidationPhases,
        cache: &crate::mempool::SignatureCache,
        network: NetworkId,
    ) -> Option<(AppStateUpdates, [u8; 32])> {
        // Signatures first, across threads; execution then skips them (see signatures.rs). A
        // block synced without its witness has none to check (`decode_proposed_payload`).
        let start = std::time::Instant::now();
        let check = if payload.is_witness_detached() {
            SignatureCheck::Detached
        } else {
            let keys = signatures::registered_keys(tree, &payload.transactions);
            SignatureCheck::Verified(signatures::verified_block(
                cache,
                &payload.transactions,
                network,
                &keys,
            )?)
        };
        phases.signatures = start.elapsed();
        let start = std::time::Instant::now();
        let mut execution = BlockExecution::new(tree, network)
            .with_signatures(check)
            .with_receipt_cache(cache.clone());
        execution.set_block_time(tree, payload.timestamp_ms)?;
        for tx in &payload.transactions {
            execution.apply_transaction(tree, tx)?;
        }
        for receipt in &payload.compute_receipts {
            execution.apply_receipt(tree, receipt)?;
        }
        // A closing epoch advances in every block, including an empty one.
        execution.advance_epoch_close(tree)?;
        phases.execute = start.elapsed();
        let start = std::time::Instant::now();
        let result = execution.finish();
        phases.finish = start.elapsed();
        result
    }
}

/// Block bytes an item with `signatures` signatures adds, body and witness together, from its
/// full canonical encoding: the body entry's prefix plus one witness prefix per signature (the
/// signature bytes move from the body to the witness). `None` if it has no canonical encoding.
fn item_bytes(encoded: Result<Vec<u8>, &'static str>, signatures: usize) -> Option<usize> {
    encoded
        .ok()
        .map(|bytes| ITEM_PREFIX_BYTES * (1 + signatures) + bytes.len())
}

/// Signatures a transaction carries in the witness.
const TX_SIGNATURES: usize = 1;
/// Signatures a receipt carries in the witness: coordinator and worker.
const RECEIPT_SIGNATURES: usize = 2;

impl<K: KVStore> App<K> for MirasetApp {
    fn produce_block(&mut self, request: ProduceBlockRequest<'_, K>) -> ProduceBlockResponse {
        // Greedy selection: a candidate is kept if it applies on top of the ones kept before it
        // (transactions first, then receipts, as execution orders them). The pool offers sender
        // chains by head fee, each in nonce order; nonce mismatches are decided without
        // executing. A candidate that fails execution is evicted from the pool (with its
        // sender's later nonces), so it cannot fail again in the next block; the failures per
        // block are bounded, and each block makes progress through them. Eviction is local to
        // this node's pool: a transaction that only failed on this fork's state is dropped and
        // must be resubmitted.
        let wait_start = std::time::Instant::now();
        heartbeat::wait_for_min_block_interval(&request, self.min_block_interval);
        heartbeat::wait_for_work_or_heartbeat(&request, &self.mempool, self.empty_block_interval);
        let build_start = std::time::Instant::now();
        let tree = request.block_tree();
        // Verify pending signatures across threads (each once while it waits in the pool).
        let pending = self.mempool.pending_txs();
        let keys = signatures::registered_keys(tree, &pending);
        let verified = signatures::verified_pending(
            self.mempool.signature_cache(),
            &pending,
            self.network,
            &keys,
        );
        // Block time: the local clock, but always after the parent block's (TODO 8.5.1).
        let timestamp_ms = now_ms().max(Self::read_chain_time_ms(tree).saturating_add(1));
        let mut execution = BlockExecution::new(tree, self.network)
            .with_signatures(SignatureCheck::Verified(verified))
            .with_receipt_cache(self.mempool.signature_cache().clone());
        execution
            .set_block_time(tree, timestamp_ms)
            .expect("a timestamp after the parent's is always accepted");
        // Byte budget: the adaptive budget (at most MAX_BLOCK_BYTES, smaller while views keep
        // timing out). A candidate that does not fit ends selection of its kind, so the block is
        // full to within one item (transactions are at most the RPC body limit). Receipts keep
        // the same share of a smaller budget as RECEIPT_RESERVED_BYTES of the full one.
        let block_budget = self.budget.bytes().min(MAX_BLOCK_BYTES);
        let mut payload_bytes = EMPTY_PAYLOAD_BYTES;
        let tx_budget = block_budget - block_budget / (MAX_BLOCK_BYTES / RECEIPT_RESERVED_BYTES);
        let mut failures = 0usize;
        let mut system_calls = 0usize;
        let selected_txs: Vec<Transaction> = self.mempool.select_txs(usize::MAX, |tx| {
            let expected = execution.account_nonce(tree, &tx.sender);
            if tx.nonce < expected {
                return TxVerdict::Skip;
            }
            if tx.nonce > expected {
                return TxVerdict::DropSender;
            }
            let Some(size) = item_bytes(tx.to_canonical_bytes(), TX_SIGNATURES) else {
                return TxVerdict::Evict;
            };
            if EMPTY_PAYLOAD_BYTES + size > MAX_BLOCK_BYTES - RECEIPT_RESERVED_BYTES {
                return TxVerdict::Evict; // could never fit a block
            }
            // An empty block takes one item up to the full limit, so an item larger than a
            // shrunk budget cannot keep every block empty.
            if payload_bytes + size > tx_budget && payload_bytes > EMPTY_PAYLOAD_BYTES {
                return TxVerdict::Stop;
            }
            if execution::is_system_call(tx) {
                if system_calls >= MAX_SYSTEM_CALLS_PER_BLOCK {
                    return TxVerdict::DropSender; // stays pooled for a later block
                }
                system_calls += 1;
            }
            if execution.try_transaction(tree, tx) {
                payload_bytes += size;
                TxVerdict::Included
            } else {
                failures += 1;
                if failures >= MAX_FAILED_CANDIDATES {
                    TxVerdict::Stop
                } else {
                    TxVerdict::Evict
                }
            }
        });
        failures = 0;
        let selected_receipts: Vec<ComputeReceipt> =
            self.mempool.select_receipts(usize::MAX, |receipt| {
                let Some(size) = item_bytes(receipt.to_canonical_bytes(), RECEIPT_SIGNATURES)
                else {
                    return ReceiptVerdict::Evict;
                };
                if EMPTY_PAYLOAD_BYTES + size > MAX_BLOCK_BYTES {
                    return ReceiptVerdict::Evict; // could never fit a block
                }
                if payload_bytes + size > block_budget && payload_bytes > EMPTY_PAYLOAD_BYTES {
                    return ReceiptVerdict::Stop;
                }
                // `apply_receipt` changes nothing when it fails, so no copy is needed.
                if execution.apply_receipt(tree, receipt).is_some() {
                    payload_bytes += size;
                    ReceiptVerdict::Included
                } else {
                    failures += 1;
                    if failures >= MAX_FAILED_CANDIDATES {
                        ReceiptVerdict::Stop
                    } else {
                        ReceiptVerdict::Evict
                    }
                }
            });

        // `finish` is the same code validators run after applying the payload, so the state
        // root and updates match what `validate_block` will compute. A closing epoch advances
        // here too, exactly as in validator execution.
        let (payload, app_state_updates) = match execution
            .advance_epoch_close(tree)
            .and_then(|()| execution.finish())
        {
            Some((updates, state_root)) => (
                BlockPayload::new(selected_txs, selected_receipts)
                    .with_timestamp_ms(timestamp_ms)
                    .with_state_root(state_root),
                updates,
            ),
            None => Self::empty_block(tree, timestamp_ms, self.network),
        };
        // Validators refuse anything over the limit; the byte accounting above keeps blocks
        // within it, and this check keeps an accounting error from stalling the chain.
        let encoded = payload.to_body_and_witness();
        let oversized = encoded.as_ref().map_or(true, |(body, witness)| {
            body.len() + witness.len() > MAX_BLOCK_BYTES
        });
        let (payload, app_state_updates) = if oversized {
            tracing::error!(
                transactions = payload.transactions.len(),
                receipts = payload.compute_receipts.len(),
                "produced block exceeds MAX_BLOCK_BYTES; proposing an empty block instead"
            );
            Self::empty_block(tree, timestamp_ms, self.network)
        } else {
            (payload, app_state_updates)
        };
        let (body, witness) = match encoded {
            Ok(parts) if !oversized => parts,
            _ => payload
                .to_body_and_witness()
                .expect("an empty block always encodes"),
        };
        let data_hash = CryptoHash::new(BlockPayload::commitment_hash_of_canonical(&body));
        let data = Data::new(vec![Datum::new(body), Datum::new(witness)]);

        if let Some(metrics) = &self.metrics {
            metrics
                .runtime()
                .record_block_production(build_start - wait_start, build_start.elapsed());
        }
        ProduceBlockResponse {
            data_hash,
            data,
            app_state_updates: Some(app_state_updates),
            validator_set_updates: None,
        }
    }

    fn validate_block(
        &mut self,
        request: ValidateBlockRequest<'_, '_, K>,
    ) -> ValidateBlockResponse {
        let start = std::time::Instant::now();
        let mut phases = ValidationPhases::default();
        let response = Self::validate(
            request,
            Validation::Live { clock_ms: now_ms() },
            &mut phases,
            self.mempool.signature_cache(),
            self.network,
        );
        if let Some(metrics) = &self.metrics {
            // Phases only for blocks that ran every phase: an invalid block stops early and
            // would add zero samples to the phases it skipped.
            let valid = matches!(response, ValidateBlockResponse::Valid { .. });
            metrics
                .runtime()
                .record_block_validation(start.elapsed(), valid.then_some(&phases));
        }
        response
    }

    /// Blocks fetched by block sync are history: their time is checked against the parent's,
    /// not against this node's clock.
    fn validate_block_for_sync(
        &mut self,
        request: ValidateBlockRequest<'_, '_, K>,
    ) -> ValidateBlockResponse {
        Self::validate(
            request,
            Validation::Sync,
            &mut ValidationPhases::default(),
            self.mempool.signature_cache(),
            self.network,
        )
    }
}

impl MirasetApp {
    /// An empty block at `timestamp_ms` on top of `tree`, with its state commitment.
    fn empty_block<K: KVStore>(
        tree: &hotstuff_rs::block_tree::accessors::app::AppBlockTreeView<'_, K>,
        timestamp_ms: u64,
        network: NetworkId,
    ) -> (BlockPayload, AppStateUpdates) {
        let payload = BlockPayload::default().with_timestamp_ms(timestamp_ms);
        let (updates, state_root) =
            Self::compute_state_updates_with_commitment(tree, &payload, network)
                .expect("empty block state commitment must succeed");
        (payload.with_state_root(state_root), updates)
    }

    /// The payload of a proposed block, if its data is a canonical body that matches
    /// `data_hash` and its witness, at most [`MAX_BLOCK_BYTES`] together. With
    /// `allow_detached` (block sync) the witness may be missing: validators drop the witnesses
    /// of old blocks, and a synced block's contents are vouched for by the certificates on it
    /// and its descendants, as its execution is. The size is checked first, so an oversized
    /// block is refused before any decoding work.
    fn decode_proposed_payload(
        data: &Data,
        data_hash: CryptoHash,
        allow_detached: bool,
    ) -> Option<BlockPayload> {
        let (body, witness) = match data.vec().as_slice() {
            [body, witness] => (body.bytes().as_slice(), Some(witness.bytes().as_slice())),
            [body] if allow_detached => (body.bytes().as_slice(), None),
            _ => return None,
        };
        if body.len() + witness.map_or(0, <[u8]>::len) > MAX_BLOCK_BYTES {
            return None;
        }
        // Domain-separated commitment hash integrity over the body as sent.
        if data_hash.bytes() != BlockPayload::commitment_hash_of_canonical(body) {
            return None;
        }
        // The witness must hash to the body's witness root (`attach_witness`).
        let payload = BlockPayload::from_data_items(body, witness).ok()?;
        // Reject any noncanonical representation.
        (payload.to_canonical_bytes().ok()?.as_slice() == body).then_some(payload)
    }

    /// Validate a proposed block. A live proposal must carry its witness and a timestamp near
    /// this validator's clock (a proposer cannot pull epoch closes forward); a synced block is
    /// history and may come without its witness ([`Validation`]).
    fn validate<K: KVStore>(
        request: ValidateBlockRequest<'_, '_, K>,
        mode: Validation,
        phases: &mut ValidationPhases,
        cache: &crate::mempool::SignatureCache,
        network: NetworkId,
    ) -> ValidateBlockResponse {
        let block = request.proposed_block();
        let start = std::time::Instant::now();
        let decoded = Self::decode_proposed_payload(
            &block.data,
            block.data_hash,
            matches!(mode, Validation::Sync),
        );
        phases.decode = start.elapsed();
        let Some(payload) = decoded else {
            return ValidateBlockResponse::Invalid;
        };

        // Validate state transitions and deterministic state commitment root
        if let Validation::Live { clock_ms: now } = mode
            && !timestamp_near_clock(payload.timestamp_ms, now)
        {
            tracing::warn!(
                block_timestamp_ms = payload.timestamp_ms,
                local_clock_ms = now,
                "refusing proposal: block timestamp too far from this validator's clock \
                 (check NTP)"
            );
            return ValidateBlockResponse::Invalid;
        }

        match Self::execute_payload(request.block_tree(), &payload, phases, cache, network) {
            Some((updates, computed_state_root)) if computed_state_root == payload.state_root => {
                ValidateBlockResponse::Valid {
                    app_state_updates: Some(updates),
                    validator_set_updates: None,
                }
            }
            _ => ValidateBlockResponse::Invalid,
        }
    }
}

#[cfg(test)]
const TEST_NETWORK: NetworkId = NetworkId::from_bytes([0x13; 32]);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::types::EpochRewardConfig;
    use crate::core::types::{ComputeReceipt, Transaction};

    #[test]
    fn test_account_and_worker_keys() {
        let acc_k = MirasetApp::account_key("alice");
        assert_eq!(acc_k, b"acc:alice".to_vec());

        let wrk_k = MirasetApp::worker_key("gpu_01");
        assert_eq!(wrk_k, b"worker:gpu_01".to_vec());

        let task_k = MirasetApp::task_key("task_99");
        assert_eq!(task_k, b"task:task_99".to_vec());
    }

    #[test]
    fn a_worker_reward_entry_reads_back() {
        let entry = MirasetApp::worker_reward_entry("gpu_01", 7);
        assert_eq!(
            MirasetApp::parse_worker_reward(&entry),
            Some(("gpu_01".to_string(), 7))
        );
        assert_eq!(MirasetApp::parse_worker_reward(&entry[..7]), None);
    }

    #[test]
    fn test_app_creation_with_mempool() {
        let mempool = Mempool::new();
        mempool
            .insert_tx(Transaction::new("alice", 1, "bob", 100, 5))
            .unwrap();
        let receipt = ComputeReceipt::new(
            "t1",
            "client_alice",
            "gpu_worker_01",
            "coord_01",
            "model_llama",
            "proof_abc",
            150,
            20,
            18,
        );
        mempool.insert_receipt(receipt).unwrap();

        let app = MirasetApp::new(mempool, TEST_NETWORK);
        assert_eq!(app.mempool().tx_count(), 1);
        assert_eq!(app.mempool().receipt_count(), 1);
    }

    #[test]
    fn test_compute_receipt_signature_verification() {
        let signing_key = crate::crypto::PqSigningKey::from_seed(&[42u8; 32]);
        let mut receipt = ComputeReceipt::new(
            "task_crypto_1",
            "alice",
            "gpu_worker",
            "coord_hq",
            "model_70b",
            "receipt_anchor",
            500,
            100,
            90,
        );

        let key = signing_key.public_key();
        // Before signing, signature is empty and must be rejected.
        assert!(receipt.verify_signature(TEST_NETWORK, key).is_err());

        // Sign with key
        receipt.sign_with(&signing_key, TEST_NETWORK);
        assert!(!receipt.signature.is_empty());
        assert_eq!(receipt.coordinator, signing_key.address());

        // Valid signature verifies ok, on its own network only
        assert!(receipt.verify_signature(TEST_NETWORK, key).is_ok());
        assert!(
            receipt
                .verify_signature(NetworkId::from_bytes([0x14; 32]), key)
                .is_err()
        );
        // Only against the key of the coordinator the receipt names.
        let other = crate::crypto::PqSigningKey::from_seed(&[43u8; 32]);
        assert!(
            receipt
                .verify_signature(TEST_NETWORK, other.public_key())
                .is_err()
        );

        // Tampering with payload fails verification
        receipt.tokens_computed = 9999;
        assert!(receipt.verify_signature(TEST_NETWORK, key).is_err());
    }

    #[test]
    fn test_apply_transaction_rejects_unsigned() {
        let tx = Transaction::new("alice_addr", 0, "bob", 100, 5);
        let sender_acc = AccountState {
            balance: 1_000,
            nonce: 0,
        };
        assert!(MirasetApp::apply_transaction_to_sender(&tx, &sender_acc).is_err());
    }

    #[test]
    fn test_apply_transaction_rejects_wrong_nonce() {
        let key = crate::crypto::PqSigningKey::from_seed(&[21u8; 32]);
        let addr = key.address();
        let mut tx = Transaction::new(&addr, 5, "bob", 100, 5); // account is at nonce 0
        tx.sign_with(&key, TEST_NETWORK, true);

        let sender_acc = AccountState {
            balance: 1_000,
            nonce: 0,
        };
        assert!(MirasetApp::apply_transaction_to_sender(&tx, &sender_acc).is_err());
    }

    #[test]
    fn test_apply_transaction_rejects_replay() {
        let key = crate::crypto::PqSigningKey::from_seed(&[23u8; 32]);
        let addr = key.address();
        let mut tx = Transaction::new(&addr, 0, "bob", 100, 5);
        tx.sign_with(&key, TEST_NETWORK, true);

        let sender_acc = AccountState {
            balance: 1_000,
            nonce: 0,
        };
        let updated = MirasetApp::apply_transaction_to_sender(&tx, &sender_acc)
            .expect("first application should succeed");
        assert_eq!(updated.nonce, 1);

        // Resubmitting the exact same (already-applied) transaction must fail
        // against the post-application account, since its nonce is now stale.
        assert!(MirasetApp::apply_transaction_to_sender(&tx, &updated).is_err());
    }

    #[test]
    fn test_apply_transaction_accepts_valid_signed_tx() {
        let key = crate::crypto::PqSigningKey::from_seed(&[22u8; 32]);
        let addr = key.address();
        let mut tx = Transaction::new(&addr, 0, "bob", 100, 5);
        tx.sign_with(&key, TEST_NETWORK, true);

        let sender_acc = AccountState {
            balance: 1_000,
            nonce: 0,
        };
        let updated = MirasetApp::apply_transaction_to_sender(&tx, &sender_acc)
            .expect("valid signed tx should apply");
        assert_eq!(updated.balance, 895);
        assert_eq!(updated.nonce, 1);
    }

    #[test]
    fn test_apply_transaction_rejects_arithmetic_overflow() {
        let key = crate::crypto::PqSigningKey::from_seed(&[24u8; 32]);
        let addr = key.address();
        // amount + fee overflows u64::MAX
        let mut tx = Transaction::new(&addr, 0, "bob", u64::MAX, 10);
        tx.sign_with(&key, TEST_NETWORK, true);

        let sender_acc = AccountState {
            balance: u64::MAX,
            nonce: 0,
        };
        assert!(MirasetApp::apply_transaction_to_sender(&tx, &sender_acc).is_err());
        assert_eq!(sender_acc.balance, u64::MAX);
        assert_eq!(sender_acc.nonce, 0);
    }

    #[test]
    fn test_reward_distribution_is_deterministic_across_worker_order() {
        let cfg = EpochRewardConfig::default();
        let w1 = WorkerInfo {
            worker_id: "worker_alpha".to_string(),
            stake: 500,
            completed_tasks: 1,
            rewards_accumulated: 0,
            active: true,
            vram_gib: 48,
            uptime_bps: 9800,
            epoch_tokens: 333,
            owner_address: "o1".to_string(),
            endpoint: String::new(),
            unbonding: 0,
            capacity_reported: false,
            capacity_epoch: 0,
            measured_uptime_bps: 0,
            measured_vram_gib: 0,
            penalty_marked: false,
            penalized_epoch: 0,
            ..WorkerInfo::default()
        };
        let w2 = WorkerInfo {
            worker_id: "worker_beta".to_string(),
            stake: 500,
            completed_tasks: 1,
            rewards_accumulated: 0,
            active: true,
            vram_gib: 80,
            uptime_bps: 9600,
            epoch_tokens: 333,
            owner_address: "o2".to_string(),
            endpoint: String::new(),
            unbonding: 0,
            capacity_reported: false,
            capacity_epoch: 0,
            measured_uptime_bps: 0,
            measured_vram_gib: 0,
            penalty_marked: false,
            penalized_epoch: 0,
            ..WorkerInfo::default()
        };
        let w3 = WorkerInfo {
            worker_id: "worker_gamma".to_string(),
            stake: 500,
            completed_tasks: 1,
            rewards_accumulated: 0,
            active: true,
            vram_gib: 24,
            uptime_bps: 9900,
            epoch_tokens: 333,
            owner_address: "o3".to_string(),
            endpoint: String::new(),
            unbonding: 0,
            capacity_reported: false,
            capacity_epoch: 0,
            measured_uptime_bps: 0,
            measured_vram_gib: 0,
            penalty_marked: false,
            penalized_epoch: 0,
            ..WorkerInfo::default()
        };

        let d1 = cfg
            .try_distribute(10_000, &[w1.clone(), w2.clone(), w3.clone()])
            .unwrap();
        let d2 = cfg.try_distribute(10_000, &[w3, w1, w2]).unwrap();
        assert_eq!(d1, d2);
    }

    #[test]
    fn test_live_proposals_must_be_stamped_near_the_validators_clock() {
        let now = 1_800_000_000_000;
        assert!(timestamp_near_clock(now, now));
        assert!(timestamp_near_clock(now + MAX_FUTURE_DRIFT_MS, now));
        assert!(!timestamp_near_clock(now + MAX_FUTURE_DRIFT_MS + 1, now));
        assert!(timestamp_near_clock(now - MAX_PAST_DRIFT_MS, now));
        assert!(!timestamp_near_clock(now - MAX_PAST_DRIFT_MS - 1, now));
        // A first block stamped near zero (to start epoch 0 in 1970) is refused.
        assert!(!timestamp_near_clock(1, now));
    }

    /// A payload with `count` transactions of `payload_len` payload bytes each, signed with a
    /// placeholder signature, and its data (body and witness).
    fn sized_block(count: usize, payload_len: usize) -> (Data, CryptoHash, usize) {
        let txs = (0..count)
            .map(|i| {
                let mut tx = Transaction::new("alice", i as u64, "bob", 1, 1);
                tx.payload = vec![7; payload_len];
                tx.signature = "ab".repeat(64);
                tx
            })
            .collect();
        let payload = BlockPayload::new(txs, Vec::new()).with_timestamp_ms(1);
        let (body, witness) = payload.to_body_and_witness().unwrap();
        let len = body.len() + witness.len();
        let hash = CryptoHash::new(BlockPayload::commitment_hash_of_canonical(&body));
        (
            Data::new(vec![Datum::new(body), Datum::new(witness)]),
            hash,
            len,
        )
    }

    #[test]
    fn test_validators_refuse_blocks_over_max_block_bytes() {
        let tx_payload = 64 * 1024;
        let fits = MAX_BLOCK_BYTES / (tx_payload + 1024);
        let (data, hash, len) = sized_block(fits, tx_payload);
        assert!(len <= MAX_BLOCK_BYTES, "{len}");
        assert!(MirasetApp::decode_proposed_payload(&data, hash, false).is_some());

        let (data, hash, len) = sized_block(fits + 2, tx_payload);
        assert!(len > MAX_BLOCK_BYTES, "{len}");
        assert!(
            MirasetApp::decode_proposed_payload(&data, hash, false).is_none(),
            "a {len}-byte block is over the limit"
        );
    }

    #[test]
    fn test_live_proposals_need_their_witness_and_sync_may_go_without() {
        let (data, hash, _) = sized_block(3, 10);
        let [body, witness] = data.vec().as_slice() else {
            unreachable!()
        };
        let body_only = Data::new(vec![body.clone()]);
        assert!(MirasetApp::decode_proposed_payload(&body_only, hash, false).is_none());
        let synced = MirasetApp::decode_proposed_payload(&body_only, hash, true).unwrap();
        assert!(synced.is_witness_detached());
        assert!(synced.transactions.iter().all(|tx| tx.signature.is_empty()));

        let full = MirasetApp::decode_proposed_payload(&data, hash, false).unwrap();
        assert!(!full.is_witness_detached());
        assert!(full.transactions.iter().all(|tx| tx.signature.len() == 128));

        // A witness that does not hash to the body's root is refused, even in sync.
        let mut other = witness.bytes().clone();
        *other.last_mut().unwrap() ^= 1;
        let forged = Data::new(vec![body.clone(), Datum::new(other)]);
        assert!(MirasetApp::decode_proposed_payload(&forged, hash, true).is_none());
        // So is a third item.
        let extra = Data::new(vec![body.clone(), witness.clone(), witness.clone()]);
        assert!(MirasetApp::decode_proposed_payload(&extra, hash, true).is_none());
    }

    #[test]
    fn test_empty_payload_size_matches_its_encoding() {
        let (body, witness) = BlockPayload::default().to_body_and_witness().unwrap();
        assert_eq!(body.len() + witness.len(), EMPTY_PAYLOAD_BYTES);
        let mut tx = Transaction::new("alice", 0, "bob", 1, 1);
        tx.signature = "cd".repeat(3_374);
        let (body, witness) = BlockPayload::new(vec![tx.clone()], Vec::new())
            .to_body_and_witness()
            .unwrap();
        assert_eq!(
            body.len() + witness.len(),
            EMPTY_PAYLOAD_BYTES + item_bytes(tx.to_canonical_bytes(), TX_SIGNATURES).unwrap()
        );
        let mut receipt = ComputeReceipt::new("t", "c", "w", "co", "m", "p", 1, 1, 1);
        receipt.signature = "01".repeat(3_374);
        receipt.worker_signature = "02".repeat(3_374);
        let (body, witness) = BlockPayload::new(Vec::new(), vec![receipt.clone()])
            .to_body_and_witness()
            .unwrap();
        assert_eq!(
            body.len() + witness.len(),
            EMPTY_PAYLOAD_BYTES
                + item_bytes(receipt.to_canonical_bytes(), RECEIPT_SIGNATURES).unwrap()
        );
    }
}
