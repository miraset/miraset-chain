//! Remote validator signer over gRPC on a Unix socket (TODO 8.3.4, key custody D3).
//!
//! A real tonic server (`miraset_chain::signer::serve`) runs on its own runtime thread; the
//! client is the `RemoteSigner` the validator uses.

use hotstuff_rs::hotstuff::types::Phase;
use hotstuff_rs::types::crypto_primitives::verify_validator_signature;
use hotstuff_rs::types::data_types::{BlockHeight, ChainID, CryptoHash, ViewNumber};
use hotstuff_rs::types::signer::{LocalKeySigner, SignError, SignRequest, ValidatorSigner};
use miraset_chain::consensus::{GuardIdentity, GuardedSigner, OpenMode, SafetyHalt, SigningGuard};
use miraset_chain::crypto::PqSigningKey;
use miraset_chain::mempool::Mempool;
use miraset_chain::network::{ChannelNetwork, ChannelNetworkHub};
use miraset_chain::node::{MirasetNode, NodeConfig, init_genesis};
use miraset_chain::signer::{
    RemoteSigner, RemoteSignerExpectation, SIGN_ATTEMPTS, SIGN_TIMEOUT, SignerService, bind_socket,
    serve,
};
use miraset_chain::storage::MemKVStore;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

const CHAIN: u64 = 1337;
const WAIT: Duration = Duration::from_secs(20);

fn key() -> PqSigningKey {
    PqSigningKey::from_seed(&[71u8; 32])
}

struct Server {
    socket: PathBuf,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<Result<(), String>>>,
    _dir: tempfile::TempDir,
}

impl Server {
    fn start() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let guard = SigningGuard::open(
            &dir.path().join("guard.redb"),
            GuardIdentity {
                chain_id: CHAIN,
                validator: key().public_key().validator_id().to_bytes(),
                genesis_hash: [0u8; 32],
            },
            OpenMode::CreateIfMissing,
        )
        .unwrap();
        let signer = GuardedSigner::new(key(), guard).unwrap();
        let socket = dir.path().join("signer.sock");
        let (stop, stopped) = oneshot::channel::<()>();
        let path = socket.clone();
        let thread = thread::spawn(move || {
            let runtime = tokio::runtime::Runtime::new().unwrap();
            runtime.block_on(async move {
                let listener = bind_socket(&path)?;
                let service = SignerService::new(signer, SafetyHalt::new());
                serve(listener, path, service, async {
                    let _ = stopped.await;
                })
                .await
            })
        });
        let deadline = Instant::now() + WAIT;
        while !socket.exists() {
            assert!(Instant::now() < deadline, "signer socket never appeared");
            thread::sleep(Duration::from_millis(10));
        }
        Self {
            socket,
            stop: Some(stop),
            thread: Some(thread),
            _dir: dir,
        }
    }

    fn client(&self) -> RemoteSigner {
        RemoteSigner::connect(&self.socket, &expect()).expect("connect")
    }

    /// Wait for the server to stop on its own (halt) and return its result.
    fn join(mut self) -> Result<(), String> {
        self.thread.take().unwrap().join().unwrap()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn expect() -> RemoteSignerExpectation {
    RemoteSignerExpectation {
        chain_id: CHAIN,
        validator: Some(key().public_key().clone()),
    }
}

fn vote(chain: u64, view: u64, block: u8) -> SignRequest {
    locked_vote(chain, view, block, view.saturating_sub(1), 0)
}

fn locked_vote(chain: u64, view: u64, block: u8, justify: u64, locked: u64) -> SignRequest {
    SignRequest::PhaseVote {
        chain_id: ChainID::new(chain),
        view: ViewNumber::new(view),
        block: CryptoHash::new([block; 32]),
        phase: Phase::Generic,
        justify_view: ViewNumber::new(justify),
        locked_view: ViewNumber::new(locked),
    }
}

#[test]
fn test_remote_signatures_verify_like_local_signatures() {
    let server = Server::start();
    let remote = server.client();
    let local = LocalKeySigner::new(key());
    assert_eq!(remote.public_key(), local.public_key());

    let requests = [
        vote(CHAIN, 3, 0xaa),
        SignRequest::TimeoutVote {
            chain_id: ChainID::new(CHAIN),
            view: ViewNumber::new(4),
        },
        SignRequest::AdvertiseBlock {
            chain_id: ChainID::new(CHAIN),
            highest_committed_block_height: BlockHeight::new(2),
        },
        SignRequest::TransportIdentity {
            chain_id: ChainID::new(CHAIN),
            noise_static_pubkey: [3u8; 32],
            not_after: 1_800_000_000,
        },
    ];
    // Hedged ML-DSA signing gives a different signature each time, so compare by verification:
    // the remote signer signs the same bytes, under the same domain and key, as a local one.
    let key = local.public_key();
    for request in &requests {
        let bytes = request.signing_bytes();
        let ours = remote.sign(request).unwrap();
        assert!(verify_validator_signature(&key, &bytes, &ours));
        assert!(verify_validator_signature(
            &key,
            &bytes,
            &local.sign(request).unwrap()
        ));
    }
}

#[test]
fn test_refusals_cross_the_wire_as_refusals() {
    let server = Server::start();
    let remote = server.client();
    remote.sign(&vote(CHAIN, 10, 0xaa)).unwrap();
    assert!(
        remote.sign(&vote(CHAIN, 10, 0xaa)).is_ok(),
        "identical re-send"
    );
    assert!(matches!(
        remote.sign(&vote(CHAIN, 9, 0xbb)),
        Err(SignError::Refused(_))
    ));
    assert!(matches!(
        remote.sign(&vote(CHAIN, 10, 0xbb)),
        Err(SignError::Refused(_))
    ));
}

/// TODO 8.5.2: the lock context crosses the wire and the signer's lock floor refuses a vote
/// building on a certificate below it.
#[test]
fn test_lock_floor_is_enforced_by_the_remote_signer() {
    let server = Server::start();
    let remote = server.client();
    remote.sign(&locked_vote(CHAIN, 10, 0xaa, 9, 8)).unwrap();
    assert!(matches!(
        remote.sign(&locked_vote(CHAIN, 11, 0xbb, 7, 0)),
        Err(SignError::Refused(reason)) if reason.contains("lock floor")
    ));
    assert!(remote.sign(&locked_vote(CHAIN, 11, 0xbb, 10, 0)).is_ok());
}

/// K3 at the signer: several nodes (primary, standby, a cloned VM) sharing one signer race to
/// sign conflicting votes for the same views. Each view gets at most one signed block.
#[test]
fn test_concurrent_clients_never_get_two_votes_signed_for_one_view() {
    const CLIENTS: u8 = 4;
    const VIEWS: u64 = 30;
    let server = Server::start();
    let signed: Arc<Mutex<HashMap<u64, HashSet<u8>>>> = Arc::default();

    let workers: Vec<_> = (0..CLIENTS)
        .map(|client_id| {
            let remote = server.client();
            let signed = Arc::clone(&signed);
            thread::spawn(move || {
                for view in 1..=VIEWS {
                    if remote.sign(&vote(CHAIN, view, client_id)).is_ok() {
                        signed
                            .lock()
                            .unwrap()
                            .entry(view)
                            .or_default()
                            .insert(client_id);
                    }
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }

    let signed = signed.lock().unwrap();
    assert!(!signed.is_empty(), "nothing was signed");
    for (view, blocks) in signed.iter() {
        assert_eq!(blocks.len(), 1, "view {view} signed for blocks {blocks:?}");
    }
}

#[test]
fn test_signer_fault_halts_the_server_and_it_signs_nothing_more() {
    let server = Server::start();
    let remote = server.client();
    assert!(matches!(
        remote.sign(&vote(CHAIN + 1, 1, 0xaa)),
        Err(SignError::Failed(_))
    ));
    assert!(matches!(
        remote.sign(&vote(CHAIN, 2, 0xaa)),
        Err(SignError::Failed(_))
    ));
    let result = server.join();
    assert!(result.unwrap_err().contains("halted"));
}

#[test]
fn test_connect_rejects_wrong_pin_and_missing_socket() {
    let server = Server::start();
    let wrong_pin = RemoteSignerExpectation {
        chain_id: CHAIN,
        validator: Some(PqSigningKey::from_seed(&[1u8; 32]).public_key().clone()),
    };
    assert!(RemoteSigner::connect(&server.socket, &wrong_pin).is_err());
    let wrong_chain = RemoteSignerExpectation {
        chain_id: CHAIN + 1,
        validator: None,
    };
    assert!(RemoteSigner::connect(&server.socket, &wrong_chain).is_err());
    assert!(RemoteSigner::connect(Path::new("/nonexistent/signer.sock"), &expect()).is_err());
}

/// A socket in front of the signer that never forwards what the signer answers on its first
/// `stalled` connections once the client has asked for a signature. The signer still receives the
/// request, so its guard records the vote: what a lost answer or a stalled disk looks like.
fn stalling_proxy(server: &Server, stalled: usize) -> PathBuf {
    /// The identity request fits below this; the signature answer does not.
    const IDENTITY_ANSWER_BYTES: usize = 2_600;
    let path = server.socket.with_file_name("proxy.sock");
    let listener = UnixListener::bind(&path).unwrap();
    let upstream = server.socket.clone();
    thread::spawn(move || {
        for (index, client) in listener.incoming().flatten().enumerate() {
            let signer = UnixStream::connect(&upstream).unwrap();
            let (mut from_client, mut to_signer) =
                (client.try_clone().unwrap(), signer.try_clone().unwrap());
            thread::spawn(move || std::io::copy(&mut from_client, &mut to_signer));
            let (mut from_signer, mut to_client) = (signer, client);
            thread::spawn(move || {
                let (mut buffer, mut forwarded) = ([0u8; 512], 0);
                while let Ok(read @ 1..) = from_signer.read(&mut buffer) {
                    forwarded += read;
                    if index < stalled && forwarded > IDENTITY_ANSWER_BYTES {
                        continue;
                    }
                    if to_client.write_all(&buffer[..read]).is_err() {
                        return;
                    }
                }
            });
        }
    });
    path
}

/// One missed deadline must not stop the validator for good: the request is sent again, on a new
/// connection, and the guard answers the same vote again and no other vote for that view.
#[test]
fn test_a_lost_answer_is_asked_for_again_and_signs_only_the_same_vote() {
    let server = Server::start();
    let proxy = stalling_proxy(&server, 1);
    let remote = RemoteSigner::connect(&proxy, &expect()).expect("connect");
    let request = vote(CHAIN, 5, 0xaa);

    let signature = remote.sign(&request).expect("signed on the second attempt");

    assert!(verify_validator_signature(
        &remote.public_key(),
        &request.signing_bytes(),
        &signature
    ));
    assert!(matches!(
        remote.sign(&vote(CHAIN, 5, 0xbb)),
        Err(SignError::Refused(_))
    ));
}

/// A signer that never answers is still a fault, after a bounded time.
#[test]
fn test_a_signer_that_never_answers_fails_after_bounded_attempts() {
    let server = Server::start();
    let proxy = stalling_proxy(&server, usize::MAX);
    let remote = RemoteSigner::connect(&proxy, &expect()).expect("connect");
    let started = Instant::now();

    let result = remote.sign(&vote(CHAIN, 5, 0xaa)).map(|_| "signed");

    assert!(
        matches!(&result, Err(SignError::Failed(reason)) if reason.contains("no answer")),
        "{result:?}"
    );
    assert!(started.elapsed() < SIGN_TIMEOUT * (SIGN_ATTEMPTS + 1));
}

/// `start` connects on a blocking thread but may drop the client on its async runtime when a
/// later startup step fails (TODO 8.5.3: a missing node-side guard). The drop must not panic,
/// which would hide that error behind "Cannot drop a runtime in a context where blocking is not
/// allowed" and crash-loop the validator.
#[test]
fn test_client_can_be_dropped_inside_an_async_runtime() {
    let server = Server::start();
    let client = server.client();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async move { drop(client) });
}

/// The validator holds no key: it signs every message through the remote signer and finalizes.
#[test]
fn test_validator_with_remote_signer_finalizes_blocks() {
    let server = Server::start();
    let remote = Arc::new(server.client());
    let public = remote.public_key();
    let vk = public.validator_id();
    let store = MemKVStore::new();
    init_genesis(store.clone(), &[(public, 100)], &[("alice", 1_000)]);
    let config = NodeConfig::devnet_with_signer(remote);
    let network = ChannelNetwork::new(vk, ChannelNetworkHub::new());
    let node = MirasetNode::start(config, store, network, Mempool::new());

    let deadline = Instant::now() + WAIT;
    while node.highest_committed_height().unwrap_or(0) < 3 {
        assert!(Instant::now() < deadline, "no finality with remote signer");
        thread::sleep(Duration::from_millis(25));
    }
}
