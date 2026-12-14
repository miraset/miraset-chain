//! Open-loop generators and sender funding.
//!
//! Each sender (and each receipt stream) is pinned to one node, because nodes do not gossip
//! their mempools: an item is proposed only when the node that admitted it leads a view.
//! A generator sends at its own fixed rate; it has at most one request in flight, so a slow
//! node shows up as generator lag rather than as unbounded client-side queueing.

use super::http::{HttpError, RpcClient};
use super::tracker::{Kind, Tracker, lock};
use super::workload::{self, TRANSFER_AMOUNT, TRANSFER_FEE};
use crate::core::types::{
    AccountState, AllowanceAction, ComputeReceipt, EpochInfo, MIN_WORKER_BOND, NetworkId,
    ProtocolParams, Transaction, WorkerBondAction,
};
use crate::crypto::PqSigningKey;
use crate::rpc::{AllowanceResponse, ApiResponse, HealthResponse, TaskSettlementResponse};
use hyper::StatusCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::time::Instant;

const FUNDING_POLL: Duration = Duration::from_millis(200);
/// Funding transfers in flight at once: below the mempool's per-sender quota (256).
const FUNDING_BATCH: usize = 200;
/// Wait before resubmitting a funding transfer the node refused for load (429, 503).
const FUNDING_RETRY: Duration = Duration::from_millis(250);

/// What a generator sends and where.
pub struct Generator {
    pub node_url: String,
    /// Node read for the chain's committed nonce when `node_url` refuses a nonce gap: the
    /// observer node, so a generator node that is itself behind (resyncing) does not make
    /// committed transfers look lost.
    pub chain_url: String,
    pub interval: Duration,
    pub end: Instant,
}

/// Largest delay between a scheduled send and the generator getting to it.
#[derive(Default)]
pub struct Lag(Mutex<Duration>);

impl Lag {
    fn record(&self, lag: Duration) {
        let mut max = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        *max = (*max).max(lag);
    }

    pub fn max(&self) -> Duration {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// An item whose send failed in transport: it may or may not have been admitted (or even
/// committed). Before it is re-sent, committed state is checked; a re-send that the node
/// answers as a conflict (409: already pending or already committed) was admitted by the
/// earlier attempt.
struct Retry<T> {
    item: T,
    scheduled: Instant,
}

enum Outcome {
    Admitted,
    Rejected(String),
    Unknown,
}

fn classify(result: Result<StatusCode, HttpError>, is_retry: bool) -> Outcome {
    match result {
        Ok(status) if status.is_success() => Outcome::Admitted,
        // 409 means already pending or already committed: our earlier attempt got in.
        Ok(StatusCode::CONFLICT) if is_retry => Outcome::Admitted,
        Ok(status) => Outcome::Rejected(format!("status {}", status.as_u16())),
        Err(_) => Outcome::Unknown,
    }
}

/// Committed nonce to resume from after a nonce-gap refusal: the higher of the generator's node
/// and the observer node, either alone if the other cannot be read.
async fn resume_nonce(client: &RpcClient, generator: &Generator, sender: &str) -> Option<u64> {
    let node = committed_nonce(client, &generator.node_url, sender).await;
    let chain = committed_nonce(client, &generator.chain_url, sender).await;
    node.max(chain)
}

/// Whether a 400 body is the node's nonce-gap refusal (`src/node/admission.rs`).
fn is_nonce_gap(body: &[u8]) -> bool {
    String::from_utf8_lossy(body).contains(crate::node::admission::NONCE_GAP)
}

/// Wait for the next scheduled send; returns its scheduled time, or `None` once the run is over.
async fn next_tick(next: &mut Instant, generator: &Generator, lag: &Lag) -> Option<Instant> {
    if *next >= generator.end {
        return None;
    }
    let scheduled = *next;
    tokio::time::sleep_until(scheduled).await;
    lag.record(Instant::now().saturating_duration_since(scheduled));
    *next += generator.interval;
    Some(scheduled)
}

pub struct TransferStream {
    pub index: usize,
    /// The chain the transfers are signed for.
    pub network: NetworkId,
    pub key: PqSigningKey,
    pub recipient: String,
}

/// Committed nonce of `address`, if readable.
async fn committed_nonce(client: &RpcClient, node_url: &str, address: &str) -> Option<u64> {
    let url = format!("{node_url}/v1/accounts/{address}");
    let response: ApiResponse<AccountState> = client.get_json(&url).await.ok()?;
    Some(response.data?.nonce)
}

pub async fn run_transfers(
    client: RpcClient,
    generator: Generator,
    stream: TransferStream,
    tracker: Arc<Mutex<Tracker>>,
    lag: Arc<Lag>,
) {
    let url = format!("{}/v1/transactions", generator.node_url);
    let sender = workload::address(&stream.key);
    let mut nonce = 0;
    let mut retry: Option<Retry<Transaction>> = None;
    let mut next = Instant::now();
    while let Some(tick) = next_tick(&mut next, &generator, &lag).await {
        let (item, scheduled, is_retry) = match retry.take() {
            Some(Retry { item, scheduled }) => {
                let committed = committed_nonce(&client, &generator.node_url, &sender).await;
                if committed.is_some_and(|c| c > item.nonce) {
                    // Got in and already committed: re-sending would re-insert it.
                    lock(&tracker).record_admitted_tx(stream.index, nonce, scheduled);
                    nonce += 1;
                    continue;
                }
                (item, scheduled, true)
            }
            None => {
                let item = workload::signed_transfer(
                    &stream.key,
                    stream.network,
                    nonce,
                    &stream.recipient,
                    TRANSFER_AMOUNT,
                    TRANSFER_FEE,
                );
                (item, tick, false)
            }
        };
        let answer = client.post_json_with_body(&url, &item).await;
        let gap = matches!(&answer, Ok((StatusCode::BAD_REQUEST, body)) if is_nonce_gap(body));
        match classify(answer.map(|(status, _)| status), is_retry) {
            Outcome::Admitted => {
                lock(&tracker).record_admitted_tx(stream.index, nonce, scheduled);
                nonce += 1;
            }
            // The node refuses our nonce as a gap: it no longer holds transfers it admitted
            // (a restarted node loses its in-memory mempool, TODO 8.5.3 faults under load).
            // Like a real client, resume from the chain's committed nonce; the dropped
            // transfers count as lost. Without this the sender was refused until the run ended.
            // The resume point is the higher of the node's and the observer's committed nonce:
            // the node accepts nothing below its own, and a node still resyncing is behind the
            // chain (8.5.3 review: resuming below the node's nonce wedged the sender on replays).
            Outcome::Rejected(_)
                if gap
                    && let Some(committed) = resume_nonce(&client, &generator, &sender).await
                    && committed < nonce =>
            {
                let mut tracker = lock(&tracker);
                tracker.record_lost_txs(stream.index, committed);
                tracker.record_rejected(Kind::Transaction, scheduled, "nonce gap (resumed)");
                nonce = committed;
            }
            // Not admitted: the nonce is free, the next transfer reuses it.
            Outcome::Rejected(reason) => {
                lock(&tracker).record_rejected(Kind::Transaction, scheduled, reason)
            }
            Outcome::Unknown => retry = Some(Retry { item, scheduled }),
        }
    }
    if let Some(Retry { scheduled, .. }) = retry {
        lock(&tracker).record_rejected(Kind::Transaction, scheduled, "transport");
    }
}

pub struct ReceiptStream {
    pub index: usize,
    /// The chain receipts are signed for.
    pub network: NetworkId,
    pub run_id: u64,
    /// The devnet's genesis coordinator key.
    pub coordinator: PqSigningKey,
    /// Owner key of this stream's registered worker; signs every receipt as the worker.
    pub worker_owner: PqSigningKey,
    pub price_per_token: u64,
    /// Funded client keys, used in turn. Each receipt locks escrow from the chosen client.
    pub clients: Vec<PqSigningKey>,
    pub worker_id: String,
}

async fn current_epoch_id(client: &RpcClient, node_url: &str) -> u64 {
    let url = format!("{node_url}/v1/epochs/current");
    let response: ApiResponse<EpochInfo> = match client.get_json(&url).await {
        Ok(response) => response,
        Err(_) => return 0,
    };
    response.data.map(|epoch| epoch.epoch_id).unwrap_or(0)
}

/// Whether task `task_id` is settled, if readable.
pub async fn task_settled(client: &RpcClient, node_url: &str, task_id: &str) -> Option<bool> {
    let url = format!("{node_url}/v1/tasks/{task_id}");
    let response: ApiResponse<TaskSettlementResponse> = client.get_json(&url).await.ok()?;
    Some(response.data?.settled)
}

pub async fn run_receipts(
    client: RpcClient,
    generator: Generator,
    stream: ReceiptStream,
    tracker: Arc<Mutex<Tracker>>,
    lag: Arc<Lag>,
) {
    let url = format!("{}/v1/receipts", generator.node_url);
    let tx_url = format!("{}/v1/transactions", generator.node_url);
    let mut seq: u64 = 0;
    let mut nonces = vec![0u64; stream.clients.len()];
    let mut retry: Option<Retry<ComputeReceipt>> = None;
    let mut next = Instant::now();
    while let Some(tick) = next_tick(&mut next, &generator, &lag).await {
        let (item, scheduled, is_retry) = match retry.take() {
            Some(Retry { item, scheduled }) => {
                if task_settled(&client, &generator.node_url, &item.task_id).await == Some(true) {
                    lock(&tracker).record_admitted_receipt(stream.index, item.task_id, scheduled);
                    seq += 1;
                    continue;
                }
                (item, scheduled, true)
            }
            None => {
                let client_index = seq as usize % stream.clients.len();
                let client_key = &stream.clients[client_index];
                let task_id = workload::task_id(stream.run_id, stream.index, seq);
                let escrow = workload::escrow_for_receipt(
                    client_key,
                    stream.network,
                    nonces[client_index],
                    &task_id,
                    &stream.worker_id,
                    stream.price_per_token,
                );
                let locked = match client.post_json(&tx_url, &escrow).await {
                    Ok(status) if status.is_success() => true,
                    Ok(status) => {
                        lock(&tracker).record_rejected(
                            Kind::Receipt,
                            tick,
                            format!("escrow status {}", status.as_u16()),
                        );
                        false
                    }
                    Err(_) => {
                        lock(&tracker).record_rejected(Kind::Receipt, tick, "escrow transport");
                        false
                    }
                };
                if !locked {
                    seq += 1;
                    continue;
                }
                let payer = workload::address(client_key);
                let next_nonce = nonces[client_index] + 1;
                let deadline = Instant::now() + Duration::from_secs(8);
                let mut escrow_ready = false;
                while Instant::now() < deadline {
                    if committed_nonce(&client, &generator.chain_url, &payer)
                        .await
                        .is_some_and(|nonce| nonce >= next_nonce)
                    {
                        escrow_ready = true;
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                if !escrow_ready {
                    lock(&tracker).record_rejected(Kind::Receipt, tick, "escrow not committed");
                    seq += 1;
                    continue;
                }
                nonces[client_index] = next_nonce;
                let epoch = current_epoch_id(&client, &generator.chain_url).await;
                let item = workload::signed_receipt(
                    stream.network,
                    &stream.coordinator,
                    &stream.worker_owner,
                    task_id,
                    &payer,
                    &stream.worker_id,
                    stream.price_per_token,
                    epoch,
                );
                (item, tick, false)
            }
        };
        match classify(client.post_json(&url, &item).await, is_retry) {
            Outcome::Admitted => {
                lock(&tracker).record_admitted_receipt(stream.index, item.task_id, scheduled);
                seq += 1;
            }
            // A rejected task ID is never reused: the next receipt gets the next sequence.
            Outcome::Rejected(reason) => {
                lock(&tracker).record_rejected(Kind::Receipt, scheduled, reason);
                seq += 1;
            }
            Outcome::Unknown => retry = Some(Retry { item, scheduled }),
        }
    }
    if let Some(Retry { scheduled, .. }) = retry {
        lock(&tracker).record_rejected(Kind::Receipt, scheduled, "transport");
    }
}

#[derive(Debug, thiserror::Error)]
pub enum FundingError {
    #[error("faucet account not readable at {url}: {source}")]
    Faucet { url: String, source: HttpError },
    #[error("faucet balance {balance} cannot fund {needed}")]
    Insufficient { balance: u64, needed: u64 },
    #[error("funding transfer {nonce} not admitted: {reason}")]
    Rejected { nonce: u64, reason: String },
    #[error("funding transfers not committed within {0:?}")]
    Timeout(Duration),
    #[error("receipt setup failed: {0}")]
    Setup(String),
}

/// The node's network id from `GET /v1/health`: transactions and receipts are signed for it.
/// A test tool may trust the node it drives; a wallet pins the id from the genesis file.
pub async fn network_id(client: &RpcClient, node_url: &str) -> Result<NetworkId, FundingError> {
    let url = format!("{node_url}/v1/health");
    let health: HealthResponse = client
        .get_json(&url)
        .await
        .map_err(|e| FundingError::Setup(format!("{url}: {e}")))?;
    Ok(health.network_id)
}

/// Genesis protocol parameters (price per token) from `GET /v1/params`.
pub async fn protocol_params(
    client: &RpcClient,
    node_url: &str,
) -> Result<ProtocolParams, FundingError> {
    let url = format!("{node_url}/v1/params");
    let response: ApiResponse<ProtocolParams> = client
        .get_json(&url)
        .await
        .map_err(|e| FundingError::Setup(format!("{url}: {e}")))?;
    response
        .data
        .ok_or_else(|| FundingError::Setup(format!("{url}: no data")))
}

/// Each client allows `coordinator` (hex) to charge it `amount` (each client's first
/// transaction) and waits until all allowances are committed (TODO 8.5.1).
pub async fn set_allowances(
    client: &RpcClient,
    node_url: &str,
    network: NetworkId,
    clients: &[PqSigningKey],
    coordinator: &str,
    amount: u64,
    timeout: Duration,
) -> Result<(), FundingError> {
    let submit = format!("{node_url}/v1/transactions");
    for key in clients {
        let action = AllowanceAction {
            coordinator: coordinator.to_string(),
            amount,
        };
        let mut tx = Transaction::new(
            workload::address(key),
            0,
            "system:allowance",
            0,
            TRANSFER_FEE,
        );
        tx.payload = action
            .to_bytes()
            .map_err(|e| FundingError::Setup(e.to_string()))?;
        tx.sign_with(key, network, true);
        match client.post_json(&submit, &tx).await {
            Ok(status) if status.is_success() => {}
            Ok(status) => {
                return Err(FundingError::Setup(format!("allowance: status {status}")));
            }
            Err(e) => return Err(FundingError::Setup(format!("allowance: {e}"))),
        }
    }
    let deadline = Instant::now() + timeout;
    for key in clients {
        let url = format!(
            "{node_url}/v1/allowances/{}/{coordinator}",
            workload::address(key)
        );
        loop {
            let response: Option<ApiResponse<AllowanceResponse>> = client.get_json(&url).await.ok();
            if response
                .and_then(|r| r.data)
                .is_some_and(|a| a.remaining == amount)
            {
                break;
            }
            if Instant::now() >= deadline {
                return Err(FundingError::Timeout(timeout));
            }
            tokio::time::sleep(FUNDING_POLL).await;
        }
    }
    Ok(())
}

/// Register one worker per `(owner key, worker id)` with the minimum bond (each owner's first
/// transaction) and wait until all are committed.
pub async fn register_workers(
    client: &RpcClient,
    node_url: &str,
    network: NetworkId,
    workers: &[(PqSigningKey, String)],
    timeout: Duration,
) -> Result<(), FundingError> {
    let submit = format!("{node_url}/v1/transactions");
    for (owner, worker_id) in workers {
        let action = WorkerBondAction::Register {
            worker_id: worker_id.clone(),
            bond_amount: MIN_WORKER_BOND,
            vram_gib: 0,
            endpoint: String::new(),
        };
        let mut tx =
            Transaction::new_worker_bond(workload::address(owner), 0, TRANSFER_FEE, action)
                .map_err(|e| FundingError::Setup(e.to_string()))?;
        tx.sign_with(owner, network, true);
        match client.post_json(&submit, &tx).await {
            Ok(status) if status.is_success() => {}
            Ok(status) => {
                return Err(FundingError::Setup(format!(
                    "registering {worker_id}: status {status}"
                )));
            }
            Err(e) => return Err(FundingError::Setup(format!("registering {worker_id}: {e}"))),
        }
    }
    let deadline = Instant::now() + timeout;
    for (_, worker_id) in workers {
        let url = format!("{node_url}/v1/workers/{worker_id}");
        while client
            .get_json::<ApiResponse<serde_json::Value>>(&url)
            .await
            .is_err()
        {
            if Instant::now() >= deadline {
                return Err(FundingError::Timeout(timeout));
            }
            tokio::time::sleep(FUNDING_POLL).await;
        }
    }
    Ok(())
}

/// Send `amount` from the faucet to each address through `node_url` and wait until all are
/// committed.
pub async fn fund(
    client: &RpcClient,
    node_url: &str,
    network: NetworkId,
    faucet: &PqSigningKey,
    recipients: &[String],
    amount: u64,
    timeout: Duration,
) -> Result<(), FundingError> {
    let faucet_address = workload::address(faucet);
    let start = account(client, node_url, &faucet_address).await?;
    let needed = amount
        .saturating_add(TRANSFER_FEE)
        .saturating_mul(recipients.len() as u64);
    if start.balance < needed {
        return Err(FundingError::Insufficient {
            balance: start.balance,
            needed,
        });
    }
    let submit = format!("{node_url}/v1/transactions");
    let deadline = Instant::now() + timeout;
    // In batches below the mempool's per-sender quota (256), each committed before the next,
    // so any number of senders can be funded from the one faucet account.
    for (batch_index, batch) in recipients.chunks(FUNDING_BATCH).enumerate() {
        let first = start.nonce + (batch_index * FUNDING_BATCH) as u64;
        for (offset, recipient) in batch.iter().enumerate() {
            let nonce = first + offset as u64;
            let tx =
                workload::signed_transfer(faucet, network, nonce, recipient, amount, TRANSFER_FEE);
            submit_funding(client, &submit, &tx, nonce, deadline).await?;
        }
        let target = first + batch.len() as u64;
        loop {
            if account(client, node_url, &faucet_address).await?.nonce >= target {
                break;
            }
            if Instant::now() >= deadline {
                return Err(FundingError::Timeout(timeout));
            }
            tokio::time::sleep(FUNDING_POLL).await;
        }
    }
    Ok(())
}

/// Submit one funding transfer, retrying while the node sheds load (429, 503): a loaded devnet
/// has full mempools, and funding must still get through as blocks drain them.
async fn submit_funding(
    client: &RpcClient,
    submit: &str,
    tx: &crate::core::types::Transaction,
    nonce: u64,
    deadline: Instant,
) -> Result<(), FundingError> {
    let mut retried = false;
    loop {
        let reason = match client.post_json(submit, tx).await {
            Ok(status) if status.is_success() => return Ok(()),
            // After a refusal that may still have admitted it (a proxy's 503, say), "already
            // known" means the transfer is in: count it as submitted.
            Ok(StatusCode::CONFLICT) if retried => return Ok(()),
            Ok(status) if is_backpressure(status) => format!("status {status}"),
            Ok(status) => {
                return Err(FundingError::Rejected {
                    nonce,
                    reason: format!("status {status}"),
                });
            }
            Err(e) => {
                return Err(FundingError::Rejected {
                    nonce,
                    reason: e.to_string(),
                });
            }
        };
        if Instant::now() >= deadline {
            return Err(FundingError::Rejected { nonce, reason });
        }
        retried = true;
        tokio::time::sleep(FUNDING_RETRY).await;
    }
}

fn is_backpressure(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE
}

async fn account(
    client: &RpcClient,
    node_url: &str,
    address: &str,
) -> Result<AccountState, FundingError> {
    let url = format!("{node_url}/v1/accounts/{address}");
    let response: ApiResponse<AccountState> =
        client
            .get_json(&url)
            .await
            .map_err(|source| FundingError::Faucet {
                url: url.clone(),
                source,
            })?;
    response.data.ok_or_else(|| FundingError::Faucet {
        url,
        source: HttpError::Body("account response without data".into()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_only_the_nodes_nonce_gap_refusal_counts_as_a_gap() {
        let body = format!(r#"{{"error":"{}"}}"#, crate::node::admission::NONCE_GAP);
        assert!(is_nonce_gap(body.as_bytes()));
        assert!(!is_nonce_gap(br#"{"error":"insufficient balance"}"#));
    }

    #[test]
    fn test_duplicate_answer_counts_as_admission_only_on_a_retry() {
        assert!(matches!(
            classify(Ok(StatusCode::CONFLICT), true),
            Outcome::Admitted
        ));
        assert!(matches!(
            classify(Ok(StatusCode::CONFLICT), false),
            Outcome::Rejected(_)
        ));
        assert!(matches!(
            classify(Ok(StatusCode::BAD_REQUEST), true),
            Outcome::Rejected(_)
        ));
        assert!(matches!(
            classify(Ok(StatusCode::OK), false),
            Outcome::Admitted
        ));
        assert!(matches!(
            classify(Ok(StatusCode::SERVICE_UNAVAILABLE), false),
            Outcome::Rejected(r) if r == "status 503"
        ));
        assert!(matches!(
            classify(Err(HttpError::Timeout(Duration::ZERO)), false),
            Outcome::Unknown
        ));
    }
}
