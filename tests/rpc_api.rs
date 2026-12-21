use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use miraset_chain::core::types::{ComputeReceipt, NetworkId, Transaction};
use miraset_chain::crypto::PqSigningKey;
use miraset_chain::mempool::Mempool;
use miraset_chain::network::{ChannelNetwork, ChannelNetworkHub};
use miraset_chain::node::{
    MirasetNode, NodeConfig, UNSALTED_GENESIS, init_genesis_with_params, network_id_for,
};

mod common;
use common::pocc::Pocc;
use miraset_chain::rpc::{
    ApiResponse, BlockAtHeightResponse, HealthResponse, LatestBlockResponse, MempoolStatusResponse,
    RpcState, SubmissionResponse, TaskSettlementResponse, create_router,
};
use miraset_chain::storage::MemKVStore;
use std::sync::Arc;
use tower::ServiceExt;

/// `NodeConfig`'s default chain id.
const TEST_CHAIN_ID: u64 = 1337;

fn validator() -> PqSigningKey {
    PqSigningKey::from_seed(&[7u8; 32])
}

/// Genesis accounts of `setup_test_node`.
fn genesis_accounts() -> Vec<(String, u64)> {
    let mut accounts: Vec<(String, u64)> = vec![
        ("alice".into(), 5000),
        ("bob".into(), 100),
        (address(&payer()), 5000),
        (client_address(), 5_000),
    ];
    accounts.extend(Pocc::default().genesis_accounts());
    accounts
}

/// The network `setup_test_node` runs: what its transactions and receipts are signed for.
fn test_network() -> NetworkId {
    let accounts = genesis_accounts();
    let refs: Vec<(&str, u64)> = accounts.iter().map(|(a, b)| (a.as_str(), *b)).collect();
    network_id_for(
        TEST_CHAIN_ID,
        &UNSALTED_GENESIS,
        &[(validator().public_key().clone(), 100)],
        &refs,
        &Pocc::default().params(),
    )
}

/// The fixture PoCC parties, signing for `test_network()`.
fn pocc() -> Pocc {
    Pocc {
        network: test_network(),
        ..Pocc::default()
    }
}

/// Funded account whose key signs the submissions in these tests.
fn payer() -> PqSigningKey {
    PqSigningKey::from_seed(&[21u8; 32])
}

/// Funded client that has allowed the fixture coordinator to charge it.
fn client() -> PqSigningKey {
    PqSigningKey::from_seed(&[24u8; 32])
}

fn client_address() -> String {
    address(&client())
}

fn coordinator() -> PqSigningKey {
    PqSigningKey::from_seed(&[22u8; 32])
}

fn address(key: &PqSigningKey) -> String {
    key.address()
}

/// A transfer carrying the sender's public key (valid before the key is registered).
fn signed_transfer(key: &PqSigningKey, nonce: u64, amount: u64) -> Transaction {
    let mut tx = Transaction::new(address(key), nonce, "bob", amount, 10);
    tx.sign_with(key, test_network(), true);
    tx
}

/// A receipt for 50 tokens (cost 100) by the fixture's coordinator and registered worker.
fn signed_receipt(task_id: &str, client: &str) -> ComputeReceipt {
    pocc().receipt(task_id, client, 50)
}

async fn post<T: serde::Serialize>(app: &axum::Router, path: &str, body: &T) -> StatusCode {
    let req = Request::builder()
        .uri(path)
        .method("POST")
        .header("Content-Type", "application/json")
        .body(Body::from(serde_json::to_vec(body).unwrap()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

fn setup_test_node() -> (Arc<MirasetNode<MemKVStore, ChannelNetwork>>, u64) {
    let keypair = validator();
    let vk = keypair.public_key().validator_id();
    let hub = ChannelNetworkHub::new();
    let network = ChannelNetwork::new(vk, hub);
    let kv_store = MemKVStore::new();

    let pocc = pocc();
    let accounts = genesis_accounts();
    let initial_accounts: Vec<(&str, u64)> =
        accounts.iter().map(|(a, b)| (a.as_str(), *b)).collect();
    init_genesis_with_params(
        kv_store.clone(),
        TEST_CHAIN_ID,
        &[(keypair.public_key().clone(), 100)],
        &initial_accounts,
        &pocc.params(),
    );

    let mempool = Mempool::new();
    let config = NodeConfig::devnet(keypair);
    let chain_id = config.chain_id;

    let node = Arc::new(MirasetNode::start(config, kv_store, network, mempool));
    assert_eq!(node.network_id(), test_network());
    // Receipts need a registered, bonded worker (TODO 8.5.1).
    assert!(node.submit_transaction(pocc.register(0)).is_ok());
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    // And a client allowance, still readable on its own endpoint. Receipts use escrow.
    assert!(
        node.submit_transaction(pocc.allow(&client(), 0, 5_000))
            .is_ok()
    );
    let coordinator = common::pocc::address(&pocc.coordinator);
    while node.get_worker(&pocc.worker_id).is_none()
        || node.allowance(&client_address(), &coordinator) == 0
    {
        assert!(
            std::time::Instant::now() < deadline,
            "worker or allowance not committed"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    (node, chain_id)
}

#[tokio::test]
async fn test_rpc_health() {
    let (node, chain_id) = setup_test_node();
    let state = RpcState { node, chain_id };
    let app = create_router(state);

    let req = Request::builder()
        .uri("/v1/health")
        .method("GET")
        .body(Body::empty())
        .unwrap();

    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let health: HealthResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(health.status, "ok");
    assert_eq!(health.chain_id, chain_id);
    assert_eq!(health.network_id, test_network());
}

#[tokio::test]
async fn test_rpc_health_reports_safety_halt_as_503() {
    let (node, chain_id) = setup_test_node();
    assert!(node.safety_halt().trigger("signing guard: test fault"));
    let app = create_router(RpcState { node, chain_id });

    let req = Request::builder()
        .uri("/v1/health")
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);

    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let health: HealthResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(health.status, "halted");
    assert_eq!(health.reason.as_deref(), Some("signing guard: test fault"));
}

#[tokio::test]
async fn test_rpc_health_omits_reason_when_healthy() {
    let (node, chain_id) = setup_test_node();
    let app = create_router(RpcState { node, chain_id });
    let req = Request::builder()
        .uri("/v1/health")
        .body(Body::empty())
        .unwrap();
    let body = app
        .oneshot(req)
        .await
        .unwrap()
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes();
    let raw: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(
        raw.get("reason").is_none(),
        "healthy response has no reason: {raw}"
    );
}

#[tokio::test]
async fn test_rpc_get_account() {
    let (node, chain_id) = setup_test_node();
    let state = RpcState { node, chain_id };
    let app = create_router(state);

    // Existing account
    let req = Request::builder()
        .uri("/v1/accounts/alice")
        .method("GET")
        .body(Body::empty())
        .unwrap();

    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let result: ApiResponse<serde_json::Value> = serde_json::from_slice(&body).unwrap();
    assert!(result.success);
    let data = result.data.unwrap();
    assert_eq!(data["balance"], 5000);
    assert_eq!(data["nonce"], 0);

    // Non-existent account
    let req_nonexistent = Request::builder()
        .uri("/v1/accounts/charlie")
        .method("GET")
        .body(Body::empty())
        .unwrap();

    let resp_nonexistent = app.oneshot(req_nonexistent).await.unwrap();
    assert_eq!(resp_nonexistent.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn test_rpc_tx_and_receipt_submission() {
    let (node, chain_id) = setup_test_node();
    let node = Arc::clone(&node);
    let state = RpcState {
        node: Arc::clone(&node),
        chain_id,
    };
    let app = create_router(state);

    // Initial mempool status
    let req = Request::builder()
        .uri("/v1/mempool")
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let status: ApiResponse<MempoolStatusResponse> = serde_json::from_slice(&body).unwrap();
    assert_eq!(status.data.unwrap().pending_txs, 0);

    // Signed, funded transfer is admitted; the same one again conflicts.
    let tx = signed_transfer(&payer(), 0, 200);
    assert_eq!(
        post(&app, "/v1/transactions", &tx).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post(&app, "/v1/transactions", &tx).await,
        StatusCode::CONFLICT
    );

    // Coordinator-signed receipt against a committed escrow is admitted; again conflicts.
    assert_eq!(
        post(
            &app,
            "/v1/transactions",
            &pocc().reserve(&client(), 1, "task_rpc_101", 100, 50)
        )
        .await,
        StatusCode::ACCEPTED
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while node.get_escrow("task_rpc_101").is_none() {
        assert!(std::time::Instant::now() < deadline, "escrow not committed");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let receipt = signed_receipt("task_rpc_101", &client_address());
    assert_eq!(
        post(&app, "/v1/receipts", &receipt).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post(&app, "/v1/receipts", &receipt).await,
        StatusCode::CONFLICT
    );

    // Check mempool status has updated
    let req = Request::builder()
        .uri("/v1/mempool")
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let status: ApiResponse<MempoolStatusResponse> = serde_json::from_slice(&body).unwrap();
    let data = status.data.unwrap();
    // The transfer can commit while the escrow is waited on. The receipt was just admitted.
    assert_eq!(data.pending_receipts, 1);
}

#[tokio::test]
async fn test_rpc_worker_and_block_query() {
    let (node, chain_id) = setup_test_node();
    let state = RpcState { node, chain_id };
    let app = create_router(state);

    // Query non-existent worker
    let req = Request::builder()
        .uri("/v1/workers/unknown_worker")
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    // Its slash history is 404 too, not an empty list.
    let req = Request::builder()
        .uri("/v1/workers/unknown_worker/slashes")
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    // A registered worker that was never slashed has an empty history.
    let req = Request::builder()
        .uri(format!("/v1/workers/{}/slashes", pocc().worker_id))
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let slashes: ApiResponse<Vec<miraset_chain::core::types::SlashRecord>> =
        serde_json::from_slice(&body).unwrap();
    assert_eq!(slashes.data, Some(vec![]));

    // Query latest block
    let req = Request::builder()
        .uri("/v1/blocks/latest")
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Query task settlement status
    let req_task = Request::builder()
        .uri("/v1/tasks/unsettled_task_123")
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp_task = app.clone().oneshot(req_task).await.unwrap();
    assert_eq!(resp_task.status(), StatusCode::OK);
    let body = resp_task.into_body().collect().await.unwrap().to_bytes();
    let task_resp: ApiResponse<TaskSettlementResponse> = serde_json::from_slice(&body).unwrap();
    assert!(!task_resp.data.unwrap().settled);

    // Test SSE block events endpoint connects with 200 OK and text/event-stream content type
    let req_events = Request::builder()
        .uri("/v1/events/blocks")
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp_events = app.oneshot(req_events).await.unwrap();
    assert_eq!(resp_events.status(), StatusCode::OK);
    assert_eq!(
        resp_events.headers().get("content-type").unwrap(),
        "text/event-stream"
    );
}

#[tokio::test]
async fn test_rpc_worker_bond_submission() {
    let (node, chain_id) = setup_test_node();
    let state = RpcState { node, chain_id };
    let app = create_router(state);

    let bond_action = miraset_chain::core::types::WorkerBondAction::Register {
        worker_id: "rpc_worker_1".to_string(),
        bond_amount: 300,
        vram_gib: 24,
        endpoint: "127.0.0.1:8080".to_string(),
    };
    let mut tx = Transaction::new_worker_bond(address(&payer()), 0, 5, bond_action).unwrap();
    tx.sign_with(&payer(), test_network(), true);
    assert_eq!(
        post(&app, "/v1/transactions", &tx).await,
        StatusCode::ACCEPTED
    );
}

#[tokio::test]
async fn test_rpc_rejects_items_that_can_never_apply() {
    let (node, chain_id) = setup_test_node();
    let app = create_router(RpcState { node, chain_id });

    // Unsigned sender.
    let unsigned = Transaction::new("alice", 0, "bob", 1, 10);
    assert_eq!(
        post(&app, "/v1/transactions", &unsigned).await,
        StatusCode::BAD_REQUEST
    );
    // Signed by a key other than the sender's.
    let mut forged = Transaction::new(address(&payer()), 0, "bob", 1, 10);
    forged.sign_with(&coordinator(), test_network(), true);
    forged.sender = address(&payer());
    assert_eq!(
        post(&app, "/v1/transactions", &forged).await,
        StatusCode::BAD_REQUEST
    );
    // No public key, and none registered for the sender yet.
    let mut keyless = Transaction::new(address(&payer()), 0, "bob", 1, 10);
    keyless.sign_with(&payer(), test_network(), false);
    assert_eq!(
        post(&app, "/v1/transactions", &keyless).await,
        StatusCode::BAD_REQUEST
    );
    // Unfunded sender.
    let broke = PqSigningKey::from_seed(&[23u8; 32]);
    assert_eq!(
        post(&app, "/v1/transactions", &signed_transfer(&broke, 0, 1)).await,
        StatusCode::BAD_REQUEST
    );
    // Overspending the committed balance.
    assert_eq!(
        post(
            &app,
            "/v1/transactions",
            &signed_transfer(&payer(), 0, 5_000)
        )
        .await,
        StatusCode::BAD_REQUEST
    );
    // Receipt without a coordinator signature; receipt whose client cannot pay.
    let unsigned_receipt = ComputeReceipt::new("t-x", "alice", "w", "c", "m", "p", 10, 1, 1);
    assert_eq!(
        post(&app, "/v1/receipts", &unsigned_receipt).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        post(&app, "/v1/receipts", &signed_receipt("t-y", "charlie")).await,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn test_rpc_rejects_replayed_nonce_and_settled_task() {
    let (node, chain_id) = setup_test_node();
    let app = create_router(RpcState {
        node: Arc::clone(&node),
        chain_id,
    });
    let payer_address = address(&payer());
    assert_eq!(
        post(&app, "/v1/transactions", &signed_transfer(&payer(), 0, 1)).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post(
            &app,
            "/v1/transactions",
            &pocc().reserve(&client(), 1, "task-replay", 100, 50)
        )
        .await,
        StatusCode::ACCEPTED
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while node.get_escrow("task-replay").is_none() {
        assert!(std::time::Instant::now() < deadline, "escrow not committed");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        post(
            &app,
            "/v1/receipts",
            &signed_receipt("task-replay", &client_address())
        )
        .await,
        StatusCode::ACCEPTED
    );
    while node.get_account(&payer_address).map(|a| a.nonce) != Some(1)
        || !node.has_task("task-replay")
    {
        assert!(std::time::Instant::now() < deadline, "items not committed");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    // Same nonce with a different payload: the nonce is already used.
    assert_eq!(
        post(&app, "/v1/transactions", &signed_transfer(&payer(), 0, 2)).await,
        StatusCode::CONFLICT
    );
    // A new receipt for a settled task (different worker reward) is a replay.
    let replay = pocc().receipt("task-replay", &client_address(), 60);
    assert_eq!(
        post(&app, "/v1/receipts", &replay).await,
        StatusCode::CONFLICT
    );
    // The next nonce is still admitted.
    assert_eq!(
        post(&app, "/v1/transactions", &signed_transfer(&payer(), 1, 1)).await,
        StatusCode::ACCEPTED
    );
}

#[tokio::test]
async fn test_rpc_epoch_endpoints() {
    let (node, chain_id) = setup_test_node();
    let state = RpcState { node, chain_id };
    let app = create_router(state);

    // 1. Query current active epoch (epoch 0 from genesis)
    let req_epoch = Request::builder()
        .uri("/v1/epochs/current")
        .method("GET")
        .body(Body::empty())
        .unwrap();

    let resp_epoch = app.clone().oneshot(req_epoch).await.unwrap();
    assert_eq!(resp_epoch.status(), StatusCode::OK);

    let body = resp_epoch.into_body().collect().await.unwrap().to_bytes();
    let epoch_resp: ApiResponse<miraset_chain::core::types::EpochInfo> =
        serde_json::from_slice(&body).unwrap();
    let current = epoch_resp.data.expect("epoch info expected");
    assert_eq!(current.epoch_id, 0);
    assert_eq!(
        current.status,
        miraset_chain::core::types::EpochStatus::Active
    );

    // 2. Query non-existent historical epoch
    let req_historical = Request::builder()
        .uri("/v1/epochs/999")
        .method("GET")
        .body(Body::empty())
        .unwrap();

    let resp_historical = app.oneshot(req_historical).await.unwrap();
    assert_eq!(resp_historical.status(), StatusCode::NOT_FOUND);
}

async fn get_json<T: serde::de::DeserializeOwned>(
    app: &axum::Router,
    uri: &str,
) -> (StatusCode, ApiResponse<T>) {
    let req = Request::builder()
        .uri(uri)
        .method("GET")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn test_rpc_block_height_queries_match_latest() {
    let (node, chain_id) = setup_test_node();
    let app = create_router(RpcState {
        node: Arc::clone(&node),
        chain_id,
    });

    // Wait for the single validator to commit at least one block.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let latest = loop {
        let (_, resp) = get_json::<LatestBlockResponse>(&app, "/v1/blocks/latest").await;
        let latest = resp.data.unwrap();
        if latest.height.is_some() || std::time::Instant::now() >= deadline {
            break latest;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    let height = latest.height.expect("a block should be committed");
    let latest_hash = latest.highest_committed_block.expect("hash with height");

    // The committed hash at that height is stable and equals the latest committed hash.
    let (status, at) =
        get_json::<BlockAtHeightResponse>(&app, &format!("/v1/blocks/{height}")).await;
    assert_eq!(status, StatusCode::OK);
    let at = at.data.unwrap();
    assert_eq!((at.height, at.hash), (height, latest_hash));

    let (status, genesis_block) = get_json::<BlockAtHeightResponse>(&app, "/v1/blocks/0").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(genesis_block.data.unwrap().height, 0);

    // Heights above the committed tip are not served.
    let (status, missing) =
        get_json::<BlockAtHeightResponse>(&app, "/v1/blocks/18446744073709551615").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(!missing.success);
}

#[tokio::test]
async fn test_rpc_block_lists_the_ids_of_the_items_it_committed() {
    let (node, chain_id) = setup_test_node();
    let app = create_router(RpcState {
        node: Arc::clone(&node),
        chain_id,
    });
    let tx = signed_transfer(&payer(), 0, 200);
    assert_eq!(
        post(
            &app,
            "/v1/transactions",
            &pocc().reserve(&client(), 1, "task_in_block", 100, 50)
        )
        .await,
        StatusCode::ACCEPTED
    );
    let escrow_deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while node.get_escrow("task_in_block").is_none() {
        assert!(
            std::time::Instant::now() < escrow_deadline,
            "escrow not committed"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let receipt = signed_receipt("task_in_block", &client_address());
    assert_eq!(
        post(&app, "/v1/transactions", &tx).await,
        StatusCode::ACCEPTED
    );
    assert_eq!(
        post(&app, "/v1/receipts", &receipt).await,
        StatusCode::ACCEPTED
    );

    let tx_id = format!("{}:0", address(&payer()));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let (mut transactions, mut receipts) = (Vec::new(), Vec::new());
    let mut next_height = 1;
    while !(transactions.contains(&tx_id) && receipts.iter().any(|id| id == "task_in_block")) {
        assert!(
            std::time::Instant::now() < deadline,
            "items not found in committed blocks"
        );
        let (status, block) =
            get_json::<BlockAtHeightResponse>(&app, &format!("/v1/blocks/{next_height}")).await;
        if status == StatusCode::OK {
            let block = block.data.unwrap();
            assert!(
                block.contents.timestamp_ms > 0,
                "committed blocks carry their time"
            );
            transactions.extend(block.contents.transactions);
            receipts.extend(block.contents.receipts);
            next_height += 1;
        } else {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }
}

#[tokio::test]
async fn test_rpc_contract_is_versioned_and_admission_is_not_finality() {
    let (node, chain_id) = setup_test_node();
    let app = create_router(RpcState { node, chain_id });

    // Unversioned client paths are gone.
    for path in [
        "/health",
        "/block/latest",
        "/account/alice",
        "/mempool/status",
    ] {
        let req = Request::builder().uri(path).body(Body::empty()).unwrap();
        let status = app.clone().oneshot(req).await.unwrap().status();
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
    }
    assert_eq!(
        post(&app, "/tx/submit", &signed_transfer(&payer(), 0, 1)).await,
        StatusCode::NOT_FOUND
    );

    // An admitted submission is reported as pending, not final.
    let tx = signed_transfer(&payer(), 0, 1);
    let req = Request::builder()
        .uri("/v1/transactions")
        .method("POST")
        .header("Content-Type", "application/json")
        .body(Body::from(serde_json::to_vec(&tx).unwrap()))
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::ACCEPTED);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let answer: ApiResponse<SubmissionResponse> = serde_json::from_slice(&body).unwrap();
    let answer = answer.data.unwrap();
    assert_eq!(answer.status, "pending");
    assert_eq!(answer.id, format!("{}:0", address(&payer())));
}

/// TODO 8.4.3 access decisions: API key on submissions, per-client rate limits, body limit.
mod access {
    use super::*;

    use axum::extract::ConnectInfo;
    use miraset_chain::rpc::{ApiKeys, RateLimit, RpcAccess, create_router_with_access};
    use std::net::SocketAddr;

    const TOKEN: &str = "control-plane-token";

    fn keys() -> ApiKeys {
        let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(TOKEN.as_bytes()));
        ApiKeys::parse(&format!("control-plane {hash}\n")).unwrap()
    }

    fn submit(path: &str, body: Vec<u8>, token: Option<&str>, ip: [u8; 4]) -> Request<Body> {
        let mut builder = Request::builder()
            .uri(path)
            .method("POST")
            .header("Content-Type", "application/json");
        if let Some(token) = token {
            builder = builder.header("Authorization", format!("Bearer {token}"));
        }
        let mut req = builder.body(Body::from(body)).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((ip, 40_000))));
        req
    }

    fn tx_body(nonce: u64) -> Vec<u8> {
        serde_json::to_vec(&signed_transfer(&payer(), nonce, 1)).unwrap()
    }

    async fn metrics_text(app: &axum::Router) -> String {
        let req = Request::builder()
            .uri("/metrics")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        String::from_utf8(body.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn test_submissions_require_a_known_api_key_and_reads_stay_open() {
        let (node, chain_id) = setup_test_node();
        let access = RpcAccess::new(Some(keys()), None).with_metrics(Arc::clone(node.metrics()));
        let app = create_router_with_access(
            RpcState {
                node: Arc::clone(&node),
                chain_id,
            },
            Arc::new(access),
        );
        let ip = [10, 0, 0, 1];

        let resp = app
            .clone()
            .oneshot(submit("/v1/transactions", tx_body(0), None, ip))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(resp.headers()["www-authenticate"], "Bearer");
        let resp = app
            .clone()
            .oneshot(submit("/v1/receipts", tx_body(0), Some("guess"), ip))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        let resp = app
            .clone()
            .oneshot(submit("/v1/transactions", tx_body(0), Some(TOKEN), ip))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);

        let req = Request::builder()
            .uri(format!("/v1/accounts/{}", address(&payer())))
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            StatusCode::OK
        );
        assert!(
            metrics_text(&app)
                .await
                .contains("miraset_rpc_rejected_total{reason=\"unauthorized\"} 2")
        );
    }

    #[tokio::test]
    async fn test_rate_limit_is_per_client_and_answers_429_with_retry_after() {
        let (node, chain_id) = setup_test_node();
        let limit = RateLimit {
            rate_per_sec: 0.01,
            burst: 2,
        };
        let access = RpcAccess::new(None, Some(limit)).with_metrics(Arc::clone(node.metrics()));
        let app = create_router_with_access(
            RpcState {
                node: Arc::clone(&node),
                chain_id,
            },
            Arc::new(access),
        );
        let first = [10, 0, 0, 1];
        for nonce in 0..2 {
            let resp = app
                .clone()
                .oneshot(submit("/v1/transactions", tx_body(nonce), None, first))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::ACCEPTED);
        }
        let resp = app
            .clone()
            .oneshot(submit("/v1/transactions", tx_body(2), None, first))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        let retry: u64 = resp.headers()["retry-after"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!(retry >= 1);
        // Another client address has its own bucket.
        let resp = app
            .clone()
            .oneshot(submit("/v1/transactions", tx_body(2), None, [10, 0, 0, 2]))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::ACCEPTED);
        assert!(
            metrics_text(&app)
                .await
                .contains("miraset_rpc_rejected_total{reason=\"rate_limited\"} 1")
        );
    }

    fn read(path: &str, token: Option<&str>, ip: [u8; 4]) -> Request<Body> {
        let mut builder = Request::builder().uri(path).method("GET");
        if let Some(token) = token {
            builder = builder.header("Authorization", format!("Bearer {token}"));
        }
        let mut req = builder.body(Body::empty()).unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((ip, 40_000))));
        req
    }

    /// Reads get their own per-client bucket when a read limit is set: 429 with Retry-After
    /// past the burst, other clients and probes unaffected, a valid key its own bucket, and a
    /// wrong key neither refused nor exempt (TODO 8.4.3 follow-up).
    #[tokio::test]
    async fn test_read_rate_limit_is_per_client_and_spares_probes() {
        let (node, chain_id) = setup_test_node();
        let slow = RateLimit {
            rate_per_sec: 0.01,
            burst: 2,
        };
        let access = RpcAccess::new(Some(keys()), None)
            .with_read_limit(Some(slow))
            .with_metrics(Arc::clone(node.metrics()));
        let app = create_router_with_access(
            RpcState {
                node: Arc::clone(&node),
                chain_id,
            },
            Arc::new(access),
        );
        let status = |req: Request<Body>| {
            let app = app.clone();
            async move { app.oneshot(req).await.unwrap().status() }
        };
        let first = [10, 0, 0, 1];
        assert_eq!(
            status(read("/v1/health", None, first)).await,
            StatusCode::OK
        );
        assert_eq!(
            status(read("/v1/blocks/latest", None, first)).await,
            StatusCode::OK
        );
        let resp = app
            .clone()
            .oneshot(read("/v1/params", None, first))
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(resp.headers().contains_key("retry-after"));
        // A wrong token counts against the same IP bucket instead of failing as 401.
        assert_eq!(
            status(read("/v1/health", Some("wrong"), first)).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        // The event stream is a read too.
        assert_eq!(
            status(read("/v1/events/blocks", None, first)).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        // Probes and metrics are not limited; another IP and a valid key have their own bucket.
        for probe in ["/livez", "/readyz", "/metrics"] {
            assert_ne!(
                status(read(probe, None, first)).await,
                StatusCode::TOO_MANY_REQUESTS
            );
        }
        assert_eq!(
            status(read("/v1/health", None, [10, 0, 0, 2])).await,
            StatusCode::OK
        );
        assert_eq!(
            status(read("/v1/health", Some(TOKEN), first)).await,
            StatusCode::OK
        );
        assert!(
            metrics_text(&app)
                .await
                .contains("miraset_rpc_rejected_total{reason=\"read_rate_limited\"} 3")
        );
    }

    /// Open event streams are bounded per client address and return their slot when the client
    /// goes away (security review, opencode/Kimi, 2026-11-28).
    #[tokio::test]
    async fn test_event_streams_are_bounded_per_client_and_freed_on_close() {
        use miraset_chain::rpc::event_streams::MAX_EVENT_STREAMS_PER_CLIENT;
        let (node, chain_id) = setup_test_node();
        let access = RpcAccess::new(None, None).with_metrics(Arc::clone(node.metrics()));
        let app = create_router_with_access(
            RpcState {
                node: Arc::clone(&node),
                chain_id,
            },
            Arc::new(access),
        );
        let open = |ip: [u8; 4]| {
            let app = app.clone();
            async move {
                app.oneshot(read("/v1/events/blocks", None, ip))
                    .await
                    .unwrap()
            }
        };
        let client = [10, 0, 0, 7];
        let mut held = Vec::new();
        for _ in 0..MAX_EVENT_STREAMS_PER_CLIENT {
            let resp = open(client).await;
            assert_eq!(resp.status(), StatusCode::OK);
            held.push(resp);
        }
        let refused = open(client).await;
        assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(refused.headers().contains_key("retry-after"));
        assert_eq!(open([10, 0, 0, 8]).await.status(), StatusCode::OK);
        // Closing one stream (dropping its body) frees the client's slot.
        held.pop();
        assert_eq!(open(client).await.status(), StatusCode::OK);
        assert!(
            metrics_text(&app)
                .await
                .contains("miraset_rpc_rejected_total{reason=\"event_streams_full\"} 1")
        );
    }

    /// Without a read limit (the default) reads are never throttled, however many.
    #[tokio::test]
    async fn test_reads_are_unlimited_by_default() {
        let (node, chain_id) = setup_test_node();
        let access = RpcAccess::new(
            None,
            Some(RateLimit {
                rate_per_sec: 0.01,
                burst: 1,
            }),
        );
        let app = create_router_with_access(RpcState { node, chain_id }, Arc::new(access));
        for _ in 0..20 {
            let resp = app
                .clone()
                .oneshot(read("/v1/health", None, [10, 0, 0, 1]))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn test_oversized_request_bodies_are_refused() {
        let (node, chain_id) = setup_test_node();
        let app = create_router(RpcState { node, chain_id });
        let mut tx = signed_transfer(&payer(), 0, 1);
        tx.payload = vec![7; miraset_chain::rpc::server::MAX_REQUEST_BODY_BYTES];
        let body = serde_json::to_vec(&tx).unwrap();
        for path in ["/v1/transactions", "/v1/receipts"] {
            let resp = app
                .clone()
                .oneshot(submit(path, body.clone(), None, [10, 0, 0, 1]))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::PAYLOAD_TOO_LARGE, "{path}");

            // Chunked: no Content-Length to reject up front, counted while reading.
            let chunks: Vec<Result<Vec<u8>, std::io::Error>> =
                body.chunks(4096).map(|c| Ok(c.to_vec())).collect();
            let stream = Body::from_stream(tokio_stream::iter(chunks));
            let mut req = Request::builder()
                .uri(path)
                .method("POST")
                .header("Content-Type", "application/json")
                .body(stream)
                .unwrap();
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 1], 1))));
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::PAYLOAD_TOO_LARGE,
                "{path} chunked"
            );
        }
    }

    #[tokio::test]
    async fn test_missing_key_is_refused_before_the_body_is_read() {
        let (node, chain_id) = setup_test_node();
        let app = create_router_with_access(
            RpcState { node, chain_id },
            Arc::new(RpcAccess::new(Some(keys()), None)),
        );
        // Neither malformed JSON nor an oversized body is looked at without a key.
        for body in [b"{not json".to_vec(), vec![b'x'; 200 * 1024]] {
            let resp = app
                .clone()
                .oneshot(submit("/v1/transactions", body, None, [10, 0, 0, 1]))
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        }
    }
}

/// TODO 8.4.3: reads say how fresh the committed state behind them is (AT11: stale reads are
/// labeled), found or not.
#[tokio::test]
async fn test_reads_are_labeled_with_committed_height_and_staleness() {
    let (node, chain_id) = setup_test_node();
    let app = create_router(RpcState {
        node: Arc::clone(&node),
        chain_id,
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while node.highest_committed_height().is_none() || node.freshness().1.is_some() {
        assert!(std::time::Instant::now() < deadline, "no fresh commit");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    let (status, found) = get_json::<serde_json::Value>(&app, "/v1/accounts/alice").await;
    assert_eq!(status, StatusCode::OK);
    let meta = found.meta.expect("meta on a read");
    assert!(!meta.stale);
    assert_eq!(meta.stale_reason, None);
    assert!(meta.committed_height.is_some());
    assert!(meta.last_commit_age_secs.is_some());

    // Not found is labeled too: absence is only as fresh as the state it was read from.
    let (status, missing) = get_json::<serde_json::Value>(&app, "/v1/accounts/nobody").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(missing.meta.is_some());

    // A halted node keeps serving its last committed state, labeled stale.
    node.safety_halt().trigger("test halt");
    let (_, after) = get_json::<serde_json::Value>(&app, "/v1/blocks/latest").await;
    let meta = after.meta.expect("meta");
    assert!(meta.stale);
    assert_eq!(meta.stale_reason.as_deref(), Some("halted"));

    // The mempool is not committed state: no freshness label.
    let (_, health) = get_json::<serde_json::Value>(&app, "/v1/mempool").await;
    assert!(health.meta.is_none());
}

#[tokio::test]
async fn test_protocol_params_are_readable() {
    let (node, chain_id) = setup_test_node();
    let app = create_router(RpcState { node, chain_id });
    let (status, resp) =
        get_json::<miraset_chain::core::types::ProtocolParams>(&app, "/v1/params").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp.data.unwrap(), Pocc::default().params());
    assert!(resp.meta.is_some());
}

#[tokio::test]
async fn test_allowances_are_readable() {
    let (node, chain_id) = setup_test_node();
    let app = create_router(RpcState { node, chain_id });
    let coordinator = common::pocc::address(&Pocc::default().coordinator);
    let (status, resp) = get_json::<miraset_chain::rpc::AllowanceResponse>(
        &app,
        &format!("/v1/allowances/{}/{coordinator}", client_address()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(resp.data.unwrap().remaining, 5_000);
}

/// Post-quantum proposal P2: the first transaction carries the sender's public key and its
/// commit registers it; from then on a transaction without the key is admitted and applies.
#[tokio::test]
async fn test_rpc_keyless_transaction_after_the_key_is_registered() {
    let (node, chain_id) = setup_test_node();
    let app = create_router(RpcState {
        node: Arc::clone(&node),
        chain_id,
    });
    let payer = payer();
    assert!(node.registered_key(&address(&payer)).is_none());
    assert_eq!(
        post(&app, "/v1/transactions", &signed_transfer(&payer, 0, 1)).await,
        StatusCode::ACCEPTED
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while node.registered_key(&address(&payer)).is_none() {
        assert!(std::time::Instant::now() < deadline, "key never registered");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert_eq!(
        node.registered_key(&address(&payer)).as_ref(),
        Some(payer.public_key())
    );
    let mut keyless = Transaction::new(address(&payer), 1, "bob", 2, 10);
    keyless.sign_with(&payer, test_network(), false);
    assert_eq!(
        post(&app, "/v1/transactions", &keyless).await,
        StatusCode::ACCEPTED
    );
    while node.get_account(&address(&payer)).map(|a| a.nonce) != Some(2) {
        assert!(
            std::time::Instant::now() < deadline,
            "keyless transfer never applied"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}
