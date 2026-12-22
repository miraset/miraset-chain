//! Admission checks for submitted transactions and compute receipts (TODO 8.4.3).
//!
//! Items are checked against **committed** state and the node's pending chain before they enter
//! the mempool, so a client cannot fill block production with items that can never apply:
//! forged signatures, replayed nonces or settled tasks, nonce gaps, fees below the floor and
//! transfers the committed balance cannot cover are refused at the RPC. Balances are not
//! accumulated over a sender's pending chain and system payloads are not interpreted here;
//! block production re-checks everything on top of its parent and evicts what fails.

use crate::core::key_rotation::{is_rotation, rotation_target};
use crate::core::types::{
    AccountState, AllowanceAction, ChallengeAction, ComputeReceipt, EpochInfo, EscrowCancel,
    EscrowReserve, EscrowStatus, JobEscrow, MAX_IDENTIFIER_BYTES, MIN_WORKER_BOND, NetworkId,
    ProtocolParams, Transaction, WorkerBondAction, WorkerInfo, submit_window_open,
};
use crate::crypto::PqPublicKey;
use crate::mempool::InsertError;

/// Refusal of a nonce that does not continue the sender's committed and pending nonces (also
/// what a client sees when a restarted node lost the transfers it had admitted).
pub const NONCE_GAP: &str = "nonce must follow the committed and pending nonces of the sender";

/// Why a transaction or receipt was not admitted to the mempool.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    #[error("already exists in mempool")]
    Duplicate,
    #[error("node is shutting down and not admitting new work")]
    Draining,
    /// The item can never apply as submitted.
    #[error("invalid: {0}")]
    Invalid(&'static str),
    /// The item, or another one with the same nonce or task, is already committed.
    #[error("already committed: {0}")]
    Replay(&'static str),
    #[error("mempool is full")]
    MempoolFull,
    #[error("too many pending transactions from this sender")]
    SenderLimit,
}

impl From<InsertError> for AdmissionError {
    fn from(err: InsertError) -> Self {
        match err {
            InsertError::Duplicate => Self::Duplicate,
            InsertError::Full => Self::MempoolFull,
            InsertError::SenderLimit => Self::SenderLimit,
            InsertError::Malformed => Self::Invalid("missing identifier"),
            InsertError::FeeTooLow => Self::Invalid("fee below the node minimum"),
            InsertError::NonceGap => Self::Invalid(NONCE_GAP),
        }
    }
}

/// Refuse identifiers longer than [`MAX_IDENTIFIER_BYTES`].
fn check_identifiers(identifiers: &[&str]) -> Result<(), AdmissionError> {
    if identifiers.iter().any(|id| id.len() > MAX_IDENTIFIER_BYTES) {
        return Err(AdmissionError::Invalid("identifier longer than 256 bytes"));
    }
    Ok(())
}

/// Check a transaction against its sender's committed account (default for a new account).
///
/// `next_nonce` is the nonce the sender's pending chain needs next: the committed nonce, or
/// one past the sender's last pending nonce. Requiring it keeps every pending chain contiguous,
/// so no admitted transaction waits on a nonce that is not pending. Clients therefore submit a
/// sender's pending sequence to one node (nodes do not share mempools). Cheap checks run before
/// the signature is verified.
pub fn check_transaction(
    tx: &Transaction,
    committed: &AccountState,
    next_nonce: u64,
    min_fee: u64,
    network: NetworkId,
    registered: Option<&PqPublicKey>,
) -> Result<(), AdmissionError> {
    if tx.sender.is_empty() || tx.recipient.is_empty() {
        return Err(AdmissionError::Invalid("missing sender or recipient"));
    }
    check_identifiers(&[&tx.sender, &tx.recipient])?;
    if tx.sender.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(AdmissionError::Invalid("sender must be lowercase hex"));
    }
    if tx.fee < min_fee {
        return Err(AdmissionError::Invalid("fee below the node minimum"));
    }
    if tx.nonce < committed.nonce {
        return Err(AdmissionError::Replay("nonce already used"));
    }
    if tx.nonce != next_nonce {
        return Err(AdmissionError::Invalid(NONCE_GAP));
    }
    let required = tx
        .amount
        .checked_add(tx.fee)
        .ok_or(AdmissionError::Invalid("amount + fee overflow"))?;
    if required > committed.balance {
        return Err(AdmissionError::Invalid("insufficient committed balance"));
    }
    // A transaction without a key is admitted only once its sender's key is committed: until
    // then each transaction must carry it (the first one registers it on commit).
    tx.verify_signature(network, registered)
        .map_err(AdmissionError::Invalid)
}

/// Refuse a transaction that pays less than the protocol minimum fee for its size; every
/// validator refuses it too (`ProtocolParams::min_fee`).
pub fn check_protocol_fee(tx: &Transaction, params: &ProtocolParams) -> Result<(), AdmissionError> {
    if tx.pays_protocol_fee(params) {
        Ok(())
    } else {
        Err(AdmissionError::Invalid(
            "fee below the protocol minimum for its size",
        ))
    }
}

/// Check a transaction to a system recipient against who may send it (TODO 8.5.1), so a
/// stranger's slash or epoch close is refused here instead of failing in every block until it
/// is evicted. Mirrors the execution rules; ordinary transfers pass unchanged.
/// `closable_epoch` is the current epoch if it may close now.
pub fn check_system_transaction(
    tx: &Transaction,
    params: &ProtocolParams,
    closable_epoch: Option<u64>,
    network: NetworkId,
    registered: Option<&PqPublicKey>,
) -> Result<(), AdmissionError> {
    match tx.recipient.as_str() {
        "system:escrow" => {
            if tx.amount == 0 {
                return Err(AdmissionError::Invalid("escrow locks a non-zero prepay"));
            }
            let action: EscrowReserve = serde_json::from_slice(&tx.payload)
                .map_err(|_| AdmissionError::Invalid("malformed escrow"))?;
            if action.job_id.is_empty()
                || action.max_tokens == 0
                || action.model_id.is_empty()
                || action.request_hash.is_empty()
                || action.assigned_worker.is_empty()
            {
                return Err(AdmissionError::Invalid("escrow is missing job fields"));
            }
            check_identifiers(&[
                &action.job_id,
                &action.model_id,
                &action.request_hash,
                &action.assigned_worker,
            ])
        }
        "system:escrow_cancel" => {
            if tx.amount != 0 {
                return Err(AdmissionError::Invalid("escrow cancel carries no amount"));
            }
            let action: EscrowCancel = serde_json::from_slice(&tx.payload)
                .map_err(|_| AdmissionError::Invalid("malformed escrow cancel"))?;
            if action.job_id.is_empty() {
                return Err(AdmissionError::Invalid("escrow cancel names no job"));
            }
            Ok(())
        }
        "system:challenge" => {
            if tx.amount != 0 {
                return Err(AdmissionError::Invalid("challenge carries no amount"));
            }
            let action: ChallengeAction = serde_json::from_slice(&tx.payload)
                .map_err(|_| AdmissionError::Invalid("malformed challenge"))?;
            if action.task_id.is_empty() {
                return Err(AdmissionError::Invalid("challenge names no task"));
            }
            Ok(())
        }
        "system:allowance" => {
            if tx.amount != 0 {
                return Err(AdmissionError::Invalid("allowance carries no amount"));
            }
            let action: AllowanceAction = serde_json::from_slice(&tx.payload)
                .map_err(|_| AdmissionError::Invalid("malformed allowance"))?;
            // By address: genesis lists only valid hybrid keys (`ProtocolParams::validate`).
            if !params.is_coordinator(&action.coordinator) {
                return Err(AdmissionError::Invalid(
                    "allowance is only for genesis coordinators",
                ));
            }
            Ok(())
        }
        "system:epoch_manager" => {
            if !params.is_governance(&tx.sender) {
                return Err(AdmissionError::Invalid(
                    "only governance may close an epoch",
                ));
            }
            let epoch_id: [u8; 8] = tx
                .payload
                .as_slice()
                .try_into()
                .ok()
                .filter(|_| tx.amount == 0)
                .ok_or(AdmissionError::Invalid(
                    "epoch close carries no amount and an 8-byte epoch id",
                ))?;
            let closable = closable_epoch.ok_or(AdmissionError::Invalid(
                "the epoch cannot close yet: it has not lasted epoch_seconds of block time, a \
                 receipt can still be challenged, or the previous epoch is still settling",
            ))?;
            if u64::from_be_bytes(epoch_id) != closable {
                return Err(AdmissionError::Invalid(
                    "epoch close names an epoch that is not the current one",
                ));
            }
            Ok(())
        }
        "system:worker_registry" => {
            let action: WorkerBondAction = serde_json::from_slice(&tx.payload)
                .map_err(|_| AdmissionError::Invalid("malformed worker registry action"))?;
            if let WorkerBondAction::Register {
                worker_id,
                endpoint,
                ..
            } = &action
            {
                check_identifiers(&[worker_id, endpoint])?;
            }
            match action {
                WorkerBondAction::Register { bond_amount, .. } if tx.amount != bond_amount => Err(
                    AdmissionError::Invalid("registration amount must equal the bond"),
                ),
                WorkerBondAction::Register { .. } => Ok(()),
                WorkerBondAction::Unbond { .. } if tx.amount != 0 => {
                    Err(AdmissionError::Invalid("unbond carries no amount"))
                }
                WorkerBondAction::Unbond { .. } => Ok(()),
                WorkerBondAction::Slash { .. } if !params.is_governance(&tx.sender) => {
                    Err(AdmissionError::Invalid("only governance may slash"))
                }
                WorkerBondAction::Slash { .. } if tx.amount != 0 => {
                    Err(AdmissionError::Invalid("slash carries no amount"))
                }
                WorkerBondAction::Slash { reason, .. } if reason.is_empty() => {
                    Err(AdmissionError::Invalid("slash requires a reason"))
                }
                WorkerBondAction::Slash { reason, .. }
                    if reason.len() > crate::core::types::MAX_SLASH_REASON_BYTES =>
                {
                    Err(AdmissionError::Invalid("slash reason too long"))
                }
                WorkerBondAction::Slash { .. } => Ok(()),
                WorkerBondAction::ReportCapacity { .. } if tx.amount != 0 => {
                    Err(AdmissionError::Invalid("capacity report carries no amount"))
                }
                WorkerBondAction::ReportCapacity { .. } => Ok(()),
            }
        }
        _ if is_rotation(tx) => {
            if tx.amount != 0 {
                return Err(AdmissionError::Invalid("key rotation carries no amount"));
            }
            if params.is_governance(&tx.sender) || params.is_coordinator(&tx.sender) {
                return Err(AdmissionError::Invalid(
                    "genesis governance and coordinator addresses cannot rotate",
                ));
            }
            rotation_target(tx, network, registered)
                .map(|_| ())
                .map_err(|_| AdmissionError::Invalid("invalid key rotation"))
        }
        _ => Ok(()),
    }
}

/// Committed state a receipt is judged against.
pub struct ReceiptContext<'a> {
    /// The network the node runs: receipts must be signed for it.
    pub network: NetworkId,
    pub params: &'a ProtocolParams,
    /// The task was already anchored or settled.
    pub task_known: bool,
    /// The committed worker the receipt names, if registered.
    pub worker: Option<&'a WorkerInfo>,
    /// Prepaid escrow for this job, if the client locked one.
    pub escrow: Option<&'a JobEscrow>,
    /// The public key registered for the worker's owner address (committed), if any.
    pub worker_key: Option<&'a PqPublicKey>,
    /// Current accounting epoch.
    pub epoch: &'a EpochInfo,
    /// Committed chain time, unix seconds.
    pub now_secs: u64,
}

/// Check a compute receipt against the submit rules (SOW §6.3, §8, REWARDS §6):
/// authorized coordinator, task not yet anchored, registered and bonded worker, client
/// confirmation, `tokens × price`, the receipt anchor, and a covering prepaid escrow, then the
/// coordinator and worker signatures. Payment itself waits for finalization.
pub fn check_receipt(
    receipt: &ComputeReceipt,
    ctx: &ReceiptContext<'_>,
) -> Result<(), AdmissionError> {
    if receipt.task_id.is_empty() || receipt.worker_id.is_empty() {
        return Err(AdmissionError::Invalid("missing task or worker identifier"));
    }
    check_identifiers(&[
        &receipt.task_id,
        &receipt.worker_id,
        &receipt.model_hash,
        &receipt.client_address,
        &receipt.coordinator_id,
        &receipt.request_hash,
        &receipt.response_stream_hash,
    ])?;
    let coordinator_key = ctx
        .params
        .coordinator_key(&receipt.coordinator)
        .ok_or(AdmissionError::Invalid("coordinator is not authorized"))?;
    if ctx.task_known {
        return Err(AdmissionError::Replay("task already submitted"));
    }
    let worker = ctx
        .worker
        .filter(|w| w.active && w.stake >= MIN_WORKER_BOND && !w.owner_address.is_empty())
        .ok_or(AdmissionError::Invalid(
            "worker is not registered with a bond",
        ))?;
    if receipt.client_address.is_empty() || !receipt.client_confirmed {
        return Err(AdmissionError::Invalid(
            "receipt must name a client that confirmed delivery",
        ));
    }
    if receipt.tokens_computed == 0 {
        return Err(AdmissionError::Invalid("receipt has no output tokens"));
    }
    if receipt
        .client_address
        .bytes()
        .any(|b| b.is_ascii_uppercase())
    {
        return Err(AdmissionError::Invalid(
            "client address must be lowercase hex",
        ));
    }
    if receipt.client_address == worker.owner_address {
        return Err(AdmissionError::Invalid(
            "client and worker owner are the same account",
        ));
    }
    let cost = receipt
        .tokens_computed
        .checked_mul(ctx.params.price_per_token)
        .ok_or(AdmissionError::Invalid("cost overflow"))?;
    if receipt.client_cost != cost || receipt.worker_reward != cost {
        return Err(AdmissionError::Invalid(
            "client_cost and worker_reward must equal tokens x price_per_token",
        ));
    }
    if receipt.price_per_token != ctx.params.price_per_token
        || receipt.epoch_id != ctx.epoch.epoch_id
    {
        return Err(AdmissionError::Invalid(
            "receipt price or epoch does not match the current epoch",
        ));
    }
    if !submit_window_open(ctx.params, ctx.epoch.start_timestamp, ctx.now_secs) {
        return Err(AdmissionError::Invalid("submit window is closed"));
    }
    let worker_key = ctx.worker_key.ok_or(AdmissionError::Invalid(
        "worker owner has no registered public key",
    ))?;
    if receipt.request_hash.is_empty()
        || receipt.response_stream_hash.is_empty()
        || receipt.worker_pubkey != worker_key.to_hex()
        || receipt.timestamp_start == 0
        || receipt.timestamp_end < receipt.timestamp_start
        || receipt.timestamp_end > ctx.now_secs
        || receipt.timestamp_start < ctx.epoch.start_timestamp
        || receipt.proof_hash != receipt.anchor_hex()
    {
        return Err(AdmissionError::Invalid(
            "receipt anchor is missing epoch, time, or job hash fields",
        ));
    }
    let escrow = ctx
        .escrow
        .filter(|escrow| escrow.status == EscrowStatus::Open)
        .ok_or(AdmissionError::Invalid("job has no open prepaid escrow"))?;
    if escrow.epoch_id != ctx.epoch.epoch_id {
        return Err(AdmissionError::Invalid(
            "the escrow was locked in an epoch that has closed; it is refunded",
        ));
    }
    if escrow.client != receipt.client_address
        || escrow.amount < cost
        || receipt.tokens_computed > escrow.max_tokens
        || escrow.model_id != receipt.model_hash
        || escrow.request_hash != receipt.request_hash
        || escrow.assigned_worker != receipt.worker_id
    {
        return Err(AdmissionError::Invalid("escrow does not cover this job"));
    }
    receipt
        .verify_signature(ctx.network, &coordinator_key)
        .map_err(AdmissionError::Invalid)?;
    receipt
        .verify_worker_signature(worker_key, ctx.network)
        .map_err(AdmissionError::Invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::PqSigningKey;

    const MIN_FEE: u64 = 1;

    fn key(seed: u8) -> PqSigningKey {
        PqSigningKey::from_seed(&[seed; 32])
    }

    fn address(key: &PqSigningKey) -> String {
        key.address()
    }

    fn public_hex(key: &PqSigningKey) -> String {
        key.public_key().to_hex()
    }

    /// A transfer by `key(1)`, carrying its public key.
    fn signed_tx(nonce: u64, amount: u64, fee: u64) -> Transaction {
        let sender = key(1);
        let mut tx = Transaction::new(address(&sender), nonce, "bob", amount, fee);
        tx.sign_with(&sender, CHAIN, true);
        tx
    }

    fn account(balance: u64, nonce: u64) -> AccountState {
        AccountState { balance, nonce }
    }

    const CHAIN: NetworkId = NetworkId::from_bytes([0x13; 32]);
    const OTHER_NETWORK: NetworkId = NetworkId::from_bytes([0x14; 32]);
    const COORDINATOR: u8 = 9;
    const WORKER_OWNER: u8 = 8;
    const PRICE: u64 = 2;

    fn params() -> ProtocolParams {
        ProtocolParams {
            coordinators: vec![public_hex(&key(COORDINATOR))],
            price_per_token: PRICE,
            ..ProtocolParams::default()
        }
    }

    fn worker() -> WorkerInfo {
        WorkerInfo {
            worker_id: "worker-1".into(),
            stake: MIN_WORKER_BOND,
            completed_tasks: 0,
            rewards_accumulated: 0,
            active: true,
            vram_gib: 24,
            uptime_bps: 10_000,
            epoch_tokens: 0,
            owner_address: address(&key(WORKER_OWNER)),
            endpoint: String::new(),
            unbonding: 0,
            capacity_reported: false,
            capacity_epoch: 0,
            measured_uptime_bps: 0,
            measured_vram_gib: 0,
            penalty_marked: false,
            penalized_epoch: 0,
            ..WorkerInfo::default()
        }
    }

    const EPOCH_START: u64 = 1_000;
    const NOW: u64 = 1_200;

    fn test_epoch() -> EpochInfo {
        EpochInfo::new(0, EPOCH_START, 1_000)
    }

    /// 5 tokens at price 2: cost 10, anchored and signed by the coordinator and the worker.
    fn signed_receipt() -> ComputeReceipt {
        let owner = key(WORKER_OWNER);
        let mut receipt =
            ComputeReceipt::new("task-1", "client", "worker-1", "coord", "m", "p", 5, 10, 10);
        receipt.epoch_id = 0;
        receipt.worker_pubkey = owner.public_key().to_hex();
        receipt.request_hash = "req".into();
        receipt.response_stream_hash = "resp".into();
        receipt.price_per_token = PRICE;
        receipt.timestamp_start = 1_100;
        receipt.timestamp_end = 1_150;
        receipt.seal_anchor();
        receipt.sign_with(&key(COORDINATOR), CHAIN);
        receipt.sign_as_worker(&owner, CHAIN);
        receipt
    }

    fn resign(mut receipt: ComputeReceipt) -> ComputeReceipt {
        receipt.seal_anchor();
        receipt.sign_with(&key(COORDINATOR), CHAIN);
        receipt.sign_as_worker(&key(WORKER_OWNER), CHAIN);
        receipt
    }

    fn covering_escrow(receipt: &ComputeReceipt, amount: u64) -> JobEscrow {
        JobEscrow {
            client: receipt.client_address.clone(),
            amount,
            max_tokens: receipt.tokens_computed.max(1),
            model_id: receipt.model_hash.clone(),
            request_hash: receipt.request_hash.clone(),
            assigned_worker: receipt.worker_id.clone(),
            status: EscrowStatus::Open,
            epoch_id: 0,
        }
    }

    fn check(
        receipt: &ComputeReceipt,
        known: bool,
        worker: Option<&WorkerInfo>,
        escrow_amount: Option<u64>,
    ) -> Result<(), AdmissionError> {
        let params = params();
        let epoch = test_epoch();
        let escrow = escrow_amount.map(|amount| covering_escrow(receipt, amount));
        check_receipt(
            receipt,
            &ReceiptContext {
                network: CHAIN,
                params: &params,
                task_known: known,
                worker,
                escrow: escrow.as_ref(),
                worker_key: Some(key(WORKER_OWNER).public_key()),
                epoch: &epoch,
                now_secs: NOW,
            },
        )
    }

    /// Every other part of the escrow covers the receipt; only the epoch it was locked in differs.
    #[test]
    fn test_a_receipt_for_an_escrow_of_a_closed_epoch_is_refused() {
        let params = params();
        let mut receipt = signed_receipt();
        receipt.epoch_id = 1;
        let receipt = resign(receipt);
        let epoch = EpochInfo::new(1, EPOCH_START, 1_000);
        let check_locked_in = |epoch_id| {
            let escrow = JobEscrow {
                epoch_id,
                ..covering_escrow(&receipt, 10)
            };
            check_receipt(
                &receipt,
                &ReceiptContext {
                    network: CHAIN,
                    params: &params,
                    task_known: false,
                    worker: Some(&worker()),
                    escrow: Some(&escrow),
                    worker_key: Some(key(WORKER_OWNER).public_key()),
                    epoch: &epoch,
                    now_secs: NOW,
                },
            )
        };
        assert_eq!(check_locked_in(1), Ok(()));
        assert!(matches!(
            check_locked_in(0),
            Err(AdmissionError::Invalid(reason)) if reason.contains("epoch that has closed")
        ));
    }

    #[test]
    fn test_valid_transaction_is_admitted() {
        assert_eq!(
            check_transaction(
                &signed_tx(3, 90, 10),
                &account(100, 3),
                3,
                MIN_FEE,
                CHAIN,
                None
            ),
            Ok(())
        );
        // Extending a pending chain: committed nonce 3, nonces 3..=5 pending.
        assert_eq!(
            check_transaction(
                &signed_tx(6, 1, 1),
                &account(100, 3),
                6,
                MIN_FEE,
                CHAIN,
                None
            ),
            Ok(())
        );
    }

    #[test]
    fn test_forged_and_unsigned_transactions_are_invalid() {
        let mut forged = signed_tx(0, 1, 1);
        forged.amount = 2; // signature no longer covers the payload
        assert!(matches!(
            check_transaction(&forged, &account(100, 0), 0, MIN_FEE, CHAIN, None),
            Err(AdmissionError::Invalid(_))
        ));
        let unsigned = Transaction::new(address(&key(1)), 0, "bob", 1, 1);
        assert!(matches!(
            check_transaction(&unsigned, &account(100, 0), 0, MIN_FEE, CHAIN, None),
            Err(AdmissionError::Invalid(_))
        ));
        // Signed for another network that shares the key, balance and nonce (TX:SIGN:v4).
        assert!(matches!(
            check_transaction(
                &signed_tx(0, 1, 1),
                &account(100, 0),
                0,
                MIN_FEE,
                OTHER_NETWORK,
                None
            ),
            Err(AdmissionError::Invalid(_))
        ));
    }

    #[test]
    fn test_used_nonce_is_a_replay_and_far_nonce_is_invalid() {
        assert_eq!(
            check_transaction(
                &signed_tx(2, 1, 1),
                &account(100, 3),
                3,
                MIN_FEE,
                CHAIN,
                None
            ),
            Err(AdmissionError::Replay("nonce already used"))
        );
        // A gap, before or after pending nonces, is refused.
        assert!(matches!(
            check_transaction(
                &signed_tx(4, 1, 1),
                &account(100, 3),
                3,
                MIN_FEE,
                CHAIN,
                None
            ),
            Err(AdmissionError::Invalid(_))
        ));
        assert!(matches!(
            check_transaction(
                &signed_tx(7, 1, 1),
                &account(100, 3),
                6,
                MIN_FEE,
                CHAIN,
                None
            ),
            Err(AdmissionError::Invalid(_))
        ));
    }

    #[test]
    fn test_unfunded_or_overflowing_transaction_is_invalid() {
        assert_eq!(
            check_transaction(
                &signed_tx(0, 95, 10),
                &account(100, 0),
                0,
                MIN_FEE,
                CHAIN,
                None
            ),
            Err(AdmissionError::Invalid("insufficient committed balance"))
        );
        assert_eq!(
            check_transaction(
                &signed_tx(0, u64::MAX, 1),
                &account(u64::MAX, 0),
                0,
                MIN_FEE,
                CHAIN,
                None
            ),
            Err(AdmissionError::Invalid("amount + fee overflow"))
        );
    }

    #[test]
    fn test_fee_floor_and_uppercase_sender_are_invalid() {
        assert_eq!(
            check_transaction(
                &signed_tx(0, 1, 0),
                &account(100, 0),
                0,
                MIN_FEE,
                CHAIN,
                None
            ),
            Err(AdmissionError::Invalid("fee below the node minimum"))
        );
        let mut upper = signed_tx(0, 1, 1);
        upper.sender = upper.sender.to_ascii_uppercase();
        assert_eq!(
            check_transaction(&upper, &account(100, 0), 0, MIN_FEE, CHAIN, None),
            Err(AdmissionError::Invalid("sender must be lowercase hex"))
        );
    }

    #[test]
    fn test_valid_receipt_is_admitted_and_replay_is_refused() {
        let w = worker();
        assert_eq!(check(&signed_receipt(), false, Some(&w), Some(10)), Ok(()));
        assert_eq!(
            check(&signed_receipt(), true, Some(&w), Some(10)),
            Err(AdmissionError::Replay("task already submitted"))
        );
    }

    #[test]
    fn test_receipts_from_unauthorized_coordinators_or_unsigned_by_the_worker_are_invalid() {
        let w = worker();
        let invalid = |r: &ComputeReceipt| {
            matches!(
                check(r, false, Some(&w), Some(10)),
                Err(AdmissionError::Invalid(_))
            )
        };
        // Signed correctly, but for another network that shares the keys.
        let mut other_chain = signed_receipt();
        other_chain.sign_with(&key(COORDINATOR), OTHER_NETWORK);
        other_chain.sign_as_worker(&key(WORKER_OWNER), OTHER_NETWORK);
        assert!(invalid(&other_chain));
        // Self-signed by a key that is not a genesis coordinator.
        let mut forged = signed_receipt();
        forged.sign_with(&key(77), CHAIN);
        assert!(invalid(&forged));
        // No worker signature, or one by another key.
        let mut unsigned = signed_receipt();
        unsigned.worker_signature.clear();
        assert!(invalid(&unsigned));
        let mut other = signed_receipt();
        other.sign_as_worker(&key(78), CHAIN);
        assert!(invalid(&other));
        // Payload changed after signing.
        let mut tampered = signed_receipt();
        tampered.tokens_computed = 50;
        assert!(invalid(&tampered));
    }

    #[test]
    fn test_receipts_need_a_bonded_worker_and_a_paying_client() {
        let w = worker();
        let invalid = |r: &ComputeReceipt, worker: Option<&WorkerInfo>, escrow: Option<u64>| {
            matches!(
                check(r, false, worker, escrow),
                Err(AdmissionError::Invalid(_))
            )
        };
        // Unknown or unbonded worker.
        assert!(invalid(&signed_receipt(), None, Some(10)));
        let unbonded = WorkerInfo {
            stake: MIN_WORKER_BOND - 1,
            active: false,
            ..worker()
        };
        assert!(invalid(&signed_receipt(), Some(&unbonded), Some(10)));
        // Cost not equal to tokens x price, in either field.
        let mut cheap = signed_receipt();
        cheap.client_cost = 9;
        assert!(invalid(&resign(cheap), Some(&w), Some(10)));
        let mut generous = signed_receipt();
        generous.worker_reward = 11;
        assert!(invalid(&resign(generous), Some(&w), Some(10)));
        // No client, unconfirmed delivery, escrow short of the cost, worker paying itself.
        let mut no_client = signed_receipt();
        no_client.client_address.clear();
        assert!(invalid(&resign(no_client), Some(&w), Some(10)));
        let mut unconfirmed = signed_receipt();
        unconfirmed.client_confirmed = false;
        assert!(invalid(&resign(unconfirmed), Some(&w), Some(10)));
        assert!(invalid(&signed_receipt(), Some(&w), Some(9)));
        assert!(invalid(&signed_receipt(), Some(&w), None));
        let mut wash = signed_receipt();
        wash.client_address = w.owner_address.clone();
        assert!(invalid(&resign(wash), Some(&w), Some(10)));
    }

    #[test]
    fn test_system_transactions_need_the_right_sender_and_no_amount() {
        let governance = key(30);
        let stranger = key(31);
        let params = ProtocolParams {
            governance: vec![public_hex(&governance)],
            ..ProtocolParams::default()
        };
        let tx = |signer: &PqSigningKey, recipient: &str, amount: u64, payload: Vec<u8>| {
            let mut tx = Transaction::new(address(signer), 0, recipient, amount, 1);
            tx.payload = payload;
            tx
        };
        let close = 0u64.to_be_bytes().to_vec();
        let slash = |amount| {
            WorkerBondAction::Slash {
                worker_id: "w".into(),
                slash_amount: 10,
                reason: "r".into(),
            }
            .to_bytes()
            .map(|p| (amount, p))
            .unwrap()
        };
        let ok =
            |t: &Transaction| check_system_transaction(t, &params, Some(0), CHAIN, None).is_ok();

        assert!(ok(&tx(
            &governance,
            "system:epoch_manager",
            0,
            close.clone()
        )));
        assert!(!ok(&tx(
            &stranger,
            "system:epoch_manager",
            0,
            close.clone()
        )));
        assert!(!ok(&tx(&governance, "system:epoch_manager", 5, close)));
        let (amount, payload) = slash(0);
        assert!(ok(&tx(
            &governance,
            "system:worker_registry",
            amount,
            payload.clone()
        )));
        assert!(!ok(&tx(
            &stranger,
            "system:worker_registry",
            0,
            payload.clone()
        )));
        assert!(!ok(&tx(&governance, "system:worker_registry", 7, payload)));
        // The reason is kept in the slash history, so its length is capped.
        let slash_with = |reason: String| {
            WorkerBondAction::Slash {
                worker_id: "w".into(),
                slash_amount: 0,
                reason,
            }
            .to_bytes()
            .unwrap()
        };
        let max = crate::core::types::MAX_SLASH_REASON_BYTES;
        assert!(ok(&tx(
            &governance,
            "system:worker_registry",
            0,
            slash_with("r".repeat(max))
        )));
        assert!(!ok(&tx(
            &governance,
            "system:worker_registry",
            0,
            slash_with("r".repeat(max + 1))
        )));
        assert!(!ok(&tx(
            &stranger,
            "system:worker_registry",
            0,
            b"garbage".to_vec()
        )));
        let unbond = WorkerBondAction::Unbond {
            worker_id: "w".into(),
            amount: 5,
        }
        .to_bytes()
        .unwrap();
        assert!(ok(&tx(
            &stranger,
            "system:worker_registry",
            0,
            unbond.clone()
        )));
        assert!(!ok(&tx(&stranger, "system:worker_registry", 5, unbond)));
        assert!(ok(&tx(&stranger, "bob", 5, Vec::new())));
    }

    /// Client-chosen strings become state keys and per-epoch index entries, so a 60 KB job id
    /// must not enter the mempool.
    #[test]
    fn test_oversized_identifiers_are_invalid() {
        let longest = "x".repeat(MAX_IDENTIFIER_BYTES);
        let oversized = "x".repeat(MAX_IDENTIFIER_BYTES + 1);
        let too_long = Err(AdmissionError::Invalid("identifier longer than 256 bytes"));
        let check = |recipient: &str, amount: u64, payload: Vec<u8>| {
            let mut tx = Transaction::new(address(&key(1)), 0, recipient, amount, 1);
            tx.payload = payload;
            check_system_transaction(&tx, &params(), None, CHAIN, None)
        };
        let escrow = |field: usize, value: &str| {
            let mut fields = ["job", "model", "hash", "worker"].map(String::from);
            fields[field] = value.to_string();
            let [job_id, model_id, request_hash, assigned_worker] = fields;
            EscrowReserve {
                job_id,
                max_tokens: 1,
                model_id,
                request_hash,
                assigned_worker,
            }
            .to_bytes()
            .unwrap()
        };
        for field in 0..4 {
            assert_eq!(check("system:escrow", 1, escrow(field, &longest)), Ok(()));
            assert_eq!(
                check("system:escrow", 1, escrow(field, &oversized)),
                too_long,
                "escrow field {field}"
            );
        }

        let register = |worker_id: &str, endpoint: &str| {
            WorkerBondAction::Register {
                worker_id: worker_id.into(),
                bond_amount: MIN_WORKER_BOND,
                vram_gib: 1,
                endpoint: endpoint.into(),
            }
            .to_bytes()
            .unwrap()
        };
        let registry = "system:worker_registry";
        assert_eq!(
            check(registry, MIN_WORKER_BOND, register(&longest, &longest)),
            Ok(())
        );
        for payload in [register(&oversized, "e"), register("w", &oversized)] {
            assert_eq!(check(registry, MIN_WORKER_BOND, payload), too_long);
        }

        let sender = key(1);
        let mut transfer = Transaction::new(address(&sender), 0, oversized.as_str(), 1, MIN_FEE);
        transfer.sign_with(&sender, CHAIN, true);
        assert_eq!(
            check_transaction(&transfer, &account(100, 0), 0, MIN_FEE, CHAIN, None),
            too_long
        );

        let mut receipt = signed_receipt();
        receipt.response_stream_hash = oversized;
        let receipt = resign(receipt);
        let owner_key = key(WORKER_OWNER).public_key().clone();
        let ctx = ReceiptContext {
            network: CHAIN,
            params: &params(),
            task_known: false,
            worker: Some(&worker()),
            escrow: Some(&covering_escrow(&receipt, 10)),
            worker_key: Some(&owner_key),
            epoch: &test_epoch(),
            now_secs: NOW,
        };
        assert_eq!(check_receipt(&receipt, &ctx), too_long);
    }

    #[test]
    fn test_zero_token_and_uppercase_client_receipts_are_invalid() {
        let w = worker();
        let mut empty = signed_receipt();
        empty.tokens_computed = 0;
        empty.client_cost = 0;
        empty.worker_reward = 0;
        assert!(matches!(
            check(&resign(empty), false, Some(&w), Some(10)),
            Err(AdmissionError::Invalid(_))
        ));
        let mut upper = signed_receipt();
        upper.client_address = "CLIENT".into();
        assert!(matches!(
            check(&resign(upper), false, Some(&w), Some(10)),
            Err(AdmissionError::Invalid(_))
        ));
    }

    /// `system:rotate_key` is validated at admission so invalid rotations do not wait in the
    /// pool (vault ADR-0021).
    #[test]
    fn test_key_rotation_is_checked_at_admission() {
        let owner = key(50);
        let new = key(51);
        let governance = key(52);
        let params = ProtocolParams {
            governance: vec![public_hex(&governance)],
            ..ProtocolParams::default()
        };
        let rotate = |signer: &PqSigningKey,
                      to: &PqSigningKey,
                      nonce: u64,
                      registered: Option<&PqPublicKey>| {
            let mut tx = Transaction::new_rotate_key(address(signer), nonce, 1, to, CHAIN);
            tx.sign_with(signer, CHAIN, false);
            check_system_transaction(&tx, &params, None, CHAIN, registered)
        };

        // A normal account may rotate to a new key, with or without a registered current key.
        assert!(rotate(&owner, &new, 0, None).is_ok());
        assert!(rotate(&owner, &new, 0, Some(owner.public_key())).is_ok());

        // Rotating to the same key, or rotating a genesis governance/coordinator address, is
        // refused (the same rules execution enforces).
        assert!(rotate(&owner, &owner, 0, Some(owner.public_key())).is_err());
        assert!(rotate(&governance, &new, 0, Some(governance.public_key())).is_err());

        // A rotation must carry no amount and a valid payload.
        let mut with_amount = Transaction::new_rotate_key(address(&owner), 0, 1, &new, CHAIN);
        with_amount.amount = 1;
        with_amount.sign_with(&owner, CHAIN, false);
        assert!(check_system_transaction(&with_amount, &params, None, CHAIN, None).is_err());

        let mut bad_payload = Transaction::new_rotate_key(address(&owner), 0, 1, &new, CHAIN);
        bad_payload.sign_with(&owner, CHAIN, false);
        bad_payload.payload.push(b'!');
        assert!(check_system_transaction(&bad_payload, &params, None, CHAIN, None).is_err());
    }

    #[test]
    fn test_epoch_close_and_allowances_are_checked_at_admission() {
        let governance = key(32);
        let params = ProtocolParams {
            governance: vec![public_hex(&governance)],
            coordinators: vec![public_hex(&key(34))],
            ..ProtocolParams::default()
        };
        let mut close = Transaction::new(address(&governance), 0, "system:epoch_manager", 0, 1);
        close.payload = 0u64.to_be_bytes().to_vec();
        assert!(
            check_system_transaction(&close, &params, None, CHAIN, None).is_err(),
            "epoch not over"
        );
        assert!(check_system_transaction(&close, &params, Some(0), CHAIN, None).is_ok());

        let allow = |coordinator: String, amount: u64| {
            let mut tx = Transaction::new(address(&key(33)), 0, "system:allowance", amount, 1);
            tx.payload = AllowanceAction {
                coordinator,
                amount: 50,
            }
            .to_bytes()
            .unwrap();
            check_system_transaction(&tx, &params, None, CHAIN, None)
        };
        assert!(allow(address(&key(34)), 0).is_ok());
        assert!(
            allow(address(&key(35)), 0).is_err(),
            "not a genesis coordinator"
        );
        assert!(allow(address(&key(34)), 5).is_err(), "no amount attached");
        assert!(allow("not-a-key".into(), 0).is_err());
        assert!(
            allow(public_hex(&key(34)), 0).is_err(),
            "a coordinator is named by address, not key"
        );
    }

    #[test]
    fn test_receipt_above_the_prepaid_escrow_is_invalid() {
        let w = worker();
        let owner = key(WORKER_OWNER);
        let params = params();
        let epoch = test_epoch();
        let receipt = signed_receipt();
        // Cost 10: an escrow of 9 does not cover it, 10 does.
        let short = covering_escrow(&receipt, 9);
        let enough = covering_escrow(&receipt, 10);
        assert!(matches!(
            check_receipt(
                &receipt,
                &ReceiptContext {
                    network: CHAIN,
                    params: &params,
                    task_known: false,
                    worker: Some(&w),
                    escrow: Some(&short),
                    worker_key: Some(owner.public_key()),
                    epoch: &epoch,
                    now_secs: NOW,
                }
            ),
            Err(AdmissionError::Invalid(_))
        ));
        assert_eq!(
            check_receipt(
                &receipt,
                &ReceiptContext {
                    network: CHAIN,
                    params: &params,
                    task_known: false,
                    worker: Some(&w),
                    escrow: Some(&enough),
                    worker_key: Some(owner.public_key()),
                    epoch: &epoch,
                    now_secs: NOW,
                }
            ),
            Ok(())
        );
    }

    /// A transaction without its key is admitted against the committed key of its sender, and
    /// refused while there is none (the first transaction must carry it).
    #[test]
    fn test_keyless_transaction_needs_a_committed_key() {
        let sender = key(1);
        let mut tx = Transaction::new(address(&sender), 3, "bob", 1, 1);
        tx.sign_with(&sender, CHAIN, false);
        assert!(matches!(
            check_transaction(&tx, &account(100, 3), 3, MIN_FEE, CHAIN, None),
            Err(AdmissionError::Invalid(_))
        ));
        assert_eq!(
            check_transaction(
                &tx,
                &account(100, 3),
                3,
                MIN_FEE,
                CHAIN,
                Some(sender.public_key())
            ),
            Ok(())
        );
        assert!(matches!(
            check_transaction(
                &tx,
                &account(100, 3),
                3,
                MIN_FEE,
                CHAIN,
                Some(key(2).public_key())
            ),
            Err(AdmissionError::Invalid(_))
        ));
    }

    /// The worker's signature is checked against its owner's committed key: none, or another
    /// key, is refused.
    #[test]
    fn test_receipt_needs_the_worker_owners_committed_key() {
        let w = worker();
        let params = params();
        let epoch = test_epoch();
        let receipt = signed_receipt();
        let escrow = covering_escrow(&receipt, 10);
        let stranger = key(79);
        let ctx = |worker_key| ReceiptContext {
            network: CHAIN,
            params: &params,
            task_known: false,
            worker: Some(&w),
            escrow: Some(&escrow),
            worker_key,
            epoch: &epoch,
            now_secs: NOW,
        };
        assert!(matches!(
            check_receipt(&receipt, &ctx(None)),
            Err(AdmissionError::Invalid(_))
        ));
        assert!(matches!(
            check_receipt(&receipt, &ctx(Some(stranger.public_key()))),
            Err(AdmissionError::Invalid(_))
        ));
    }
}
