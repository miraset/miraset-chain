//! Workload items: run-scoped throwaway keys, signed transfers and receipts co-signed by the
//! devnet's genesis coordinator and a run-scoped worker.
//!
//! Every derived key here comes from a random run ID and is used only for one load run on a
//! devnet; none of them is a validator, faucet or coordinator key.

use crate::core::types::{ComputeReceipt, MIR, NetworkId, ProtocolParams, Transaction};
use crate::crypto::PqSigningKey;
use sha2::{Digest, Sha256};

/// Fee on every generated transfer and system call (a constant keeps ordering by sender and
/// nonce, as in `Mempool::insert_tx`). Devnets leave the protocol minimum fee at zero; a chain
/// that prices bytes above this is refused at start (`fee_covers`).
pub const TRANSFER_FEE: u64 = 10 * MIR;
/// Upper bound on the encoded size of any transaction the loadgen signs (a key-carrying
/// worker registration is the largest, about 5.5 KB).
const MAX_GENERATED_TX_BYTES: usize = 8 * 1024;

/// Whether `TRANSFER_FEE` pays the protocol minimum fee of every transaction the loadgen signs.
pub fn fee_covers(params: &ProtocolParams) -> bool {
    params
        .min_fee(MAX_GENERATED_TX_BYTES)
        .is_some_and(|min| min <= TRANSFER_FEE)
}
pub const TRANSFER_AMOUNT: u64 = MIR;
/// Output tokens per receipt; the client pays `RECEIPT_TOKENS × price_per_token` (TODO 8.5.1).
pub const RECEIPT_TOKENS: u64 = 5;

const DOMAIN: &[u8] = b"miraset-loadgen-v1";

/// Deterministic throwaway key for `(run_id, role, index)`.
pub fn derive_key(run_id: u64, role: &str, index: usize) -> PqSigningKey {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN);
    hasher.update(run_id.to_be_bytes());
    hasher.update((role.len() as u32).to_be_bytes());
    hasher.update(role.as_bytes());
    hasher.update((index as u64).to_be_bytes());
    PqSigningKey::from_seed(&hasher.finalize().into())
}

pub fn address(key: &PqSigningKey) -> String {
    key.address()
}

pub fn signed_transfer(
    key: &PqSigningKey,
    network: NetworkId,
    nonce: u64,
    recipient: &str,
    amount: u64,
    fee: u64,
) -> Transaction {
    let mut tx = Transaction::new(address(key), nonce, recipient, amount, fee);
    // Load senders submit faster than their first transaction commits, and a transaction
    // without a key is admitted only once the sender's key is committed: carry it every time.
    tx.sign_with(key, network, true);
    tx
}

/// Task ID of receipt `seq` of stream `stream`. Zero-padded so a node's mempool, which orders
/// receipts by task ID, takes each stream's receipts in submission order.
pub fn task_id(run_id: u64, stream: usize, seq: u64) -> String {
    format!("lg-{run_id:016x}-{stream:03}-{seq:012}")
}

/// Worker registered for receipt stream `stream` of run `run_id`.
pub fn worker_id(run_id: u64, stream: usize) -> String {
    format!("lg-{run_id:016x}-worker-{stream:03}")
}

/// The job a load receipt is for: who pays, which worker ran it, at what price and epoch.
pub struct ReceiptJob<'a> {
    pub task_id: &'a str,
    pub client_address: &'a str,
    pub worker_id: &'a str,
    pub price_per_token: u64,
    pub epoch_id: u64,
}

/// A receipt for `RECEIPT_TOKENS` of `job`, signed by the coordinator and by the worker's owner
/// key.
pub fn signed_receipt(
    network: NetworkId,
    coordinator: &PqSigningKey,
    worker_owner: &PqSigningKey,
    job: &ReceiptJob<'_>,
) -> ComputeReceipt {
    let ReceiptJob {
        task_id,
        client_address,
        worker_id,
        price_per_token,
        epoch_id,
    } = *job;
    let cost = RECEIPT_TOKENS.saturating_mul(price_per_token);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let mut receipt = ComputeReceipt::new(
        task_id,
        client_address,
        worker_id,
        "loadgen-coordinator",
        "loadgen-model",
        "loadgen-receipt-anchor",
        RECEIPT_TOKENS,
        cost,
        cost,
    );
    receipt.epoch_id = epoch_id;
    receipt.worker_pubkey = worker_owner.public_key().to_hex();
    receipt.request_hash = format!("req:{task_id}");
    receipt.response_stream_hash = format!("resp:{task_id}");
    receipt.price_per_token = price_per_token;
    receipt.timestamp_start = now;
    receipt.timestamp_end = now;
    receipt.seal_anchor();
    receipt.sign_with(coordinator, network);
    receipt.sign_as_worker(worker_owner, network);
    receipt
}

/// Escrow that covers [`signed_receipt`] for the same task, model, and worker.
pub fn escrow_for_receipt(
    client: &PqSigningKey,
    network: NetworkId,
    nonce: u64,
    task_id: &str,
    worker_id: &str,
    price_per_token: u64,
) -> Transaction {
    let cost = RECEIPT_TOKENS.saturating_mul(price_per_token);
    let action = crate::core::types::EscrowReserve {
        job_id: task_id.to_string(),
        max_tokens: RECEIPT_TOKENS,
        model_id: "loadgen-model".into(),
        request_hash: format!("req:{task_id}"),
        assigned_worker: worker_id.to_string(),
    };
    let mut tx = Transaction::new(address(client), nonce, "system:escrow", cost, TRANSFER_FEE);
    tx.payload = action.to_bytes().expect("escrow payload");
    tx.sign_with(client, network, true);
    tx
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_fixed_fee_covers_only_chains_that_price_below_it() {
        assert!(fee_covers(&ProtocolParams::default()));
        let cheap = ProtocolParams {
            fee_base: TRANSFER_FEE,
            ..ProtocolParams::default()
        };
        assert!(fee_covers(&cheap));
        let priced = ProtocolParams {
            fee_per_byte: MIR,
            ..ProtocolParams::default()
        };
        assert!(!fee_covers(&priced));
        // A real transfer and a key-carrying registration fit the size bound.
        let key = derive_key(1, "sender", 0);
        let mut tx = Transaction::new(address(&key), 0, "bob", 1, TRANSFER_FEE);
        tx.payload = vec![0; 512];
        tx.sign_with(&key, NetworkId::from_bytes([1; 32]), true);
        assert!(tx.encoded_len().unwrap() < MAX_GENERATED_TX_BYTES);
    }

    #[test]
    fn test_derived_keys_depend_on_run_role_and_index() {
        let base = address(&derive_key(1, "sender", 0));
        assert_eq!(base, address(&derive_key(1, "sender", 0)));
        assert_ne!(base, address(&derive_key(2, "sender", 0)));
        assert_ne!(base, address(&derive_key(1, "coordinator", 0)));
        assert_ne!(base, address(&derive_key(1, "sender", 1)));
    }

    #[test]
    fn test_task_ids_sort_in_submission_order() {
        let ids: Vec<String> = [9, 10, 100, 1_000_000]
            .iter()
            .map(|s| task_id(7, 2, *s))
            .collect();
        let mut sorted = ids.clone();
        sorted.sort();
        assert_eq!(ids, sorted);
        assert_ne!(task_id(7, 1, 5), task_id(7, 2, 5));
    }

    const NET_A: NetworkId = NetworkId::from_bytes([0xa; 32]);
    const NET_B: NetworkId = NetworkId::from_bytes([0xb; 32]);

    #[test]
    fn test_generated_items_carry_valid_signatures() {
        let sender = derive_key(3, "sender", 0);
        let tx = signed_transfer(
            &sender,
            NET_A,
            4,
            "recipient",
            TRANSFER_AMOUNT,
            TRANSFER_FEE,
        );
        assert!(tx.verify_signature(NET_A, None).is_ok());
        assert!(
            tx.verify_signature(NET_B, None).is_err(),
            "signed for NET_A only"
        );
        assert_eq!(tx.nonce, 4);

        let coordinator = derive_key(3, "coordinator", 0);
        let owner = derive_key(3, "worker", 0);
        let receipt = signed_receipt(
            NET_A,
            &coordinator,
            &owner,
            &ReceiptJob {
                task_id: &task_id(3, 0, 1),
                client_address: &address(&sender),
                worker_id: "w",
                price_per_token: 2,
                epoch_id: 0,
            },
        );
        assert_eq!(receipt.proof_hash, receipt.anchor_hex());
        assert!(
            receipt
                .verify_signature(NET_A, coordinator.public_key())
                .is_ok()
        );
        assert!(
            receipt
                .verify_worker_signature(owner.public_key(), NET_A)
                .is_ok()
        );
        // Signed for NET_A: neither signature holds on another network.
        assert!(
            receipt
                .verify_signature(NET_B, coordinator.public_key())
                .is_err()
        );
        assert!(
            receipt
                .verify_worker_signature(owner.public_key(), NET_B)
                .is_err()
        );
        assert_eq!(receipt.client_cost, RECEIPT_TOKENS * 2);
        assert_eq!(receipt.worker_reward, RECEIPT_TOKENS * 2);
        assert!(receipt.client_confirmed);
    }
}
