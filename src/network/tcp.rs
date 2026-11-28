//! Static-peer TCP transport for `hotstuff_rs`, authenticated with Noise (TODO 8.4.1).
//!
//! Each configured peer gets its own outbound worker with a bounded queue and a persistent
//! connection, so an unreachable or slow peer only delays (and eventually drops) its own
//! messages instead of stalling delivery to the rest of the validator set. Peer addresses are
//! `host:port` strings resolved at connect time, so container/DNS names work.
//!
//! **Identity (8.4.1, `docs/adr/proposal-transport-identity.md`).** Every connection starts with
//! a Noise `XX` handshake in which each side proves its validator key (`noise.rs`). Outbound
//! connections accept only the validator they dialled; inbound ones (`inbound.rs`) only
//! configured validators, and the message origin is the proven key. A frame is
//! `u32 BE plaintext length ‖ encrypted chunks`; nothing in it names the sender.
//!
//! **Lanes (8.4.6, `docs/adr/proposal-transport-striping.md`).** A validator pair runs
//! `lanes` authenticated connections per direction (default 1). Every message is cut into
//! fragments (`fragments.rs`); a peer's lane workers share its queue and each takes the next
//! fragment when its socket accepts more, so a lane slowed by loss carries less. The receiver
//! joins the fragments of a peer whichever lane they arrive on.
//!
//! **Memory (8.5.2 F6).** Queues are bounded in bytes as well as messages: per-validator and
//! global inbound budgets (with TCP backpressure), and a per-peer outbound budget (frames over it
//! are dropped). Reservations travel with the queued item and return when it is dropped.

use borsh::BorshSerialize;
use hotstuff_rs::networking::messages::Message;
use hotstuff_rs::networking::network::Network;
use hotstuff_rs::types::crypto_primitives::VerifyingKey;
use hotstuff_rs::types::update_sets::ValidatorSetUpdates;
use hotstuff_rs::types::validator_set::ValidatorSet;
use socket2::{SockRef, TcpKeepalive};
use std::collections::HashMap;
use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::byte_budget::{ByteBudget, Reservation};
use super::fragments::Reassembler;
use super::inbound::{Acceptor, Budgets};
use super::noise::{TransportIdentity, TransportRejections};
use super::outbound::{PeerWorker, Stripes};
use crate::observability::TransportTraffic;
use crate::observability::send_delay::MessageKind;

/// Largest plaintext message (borsh `Message`).
pub(crate) const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const INBOUND_QUEUE_CAPACITY: usize = 4096;
const PEER_QUEUE_CAPACITY: usize = 1024;
/// Bytes of frames from one validator waiting for the replica (room for four maximum frames).
const PEER_INBOUND_BYTES: usize = 4 * MAX_FRAME_BYTES;
/// Bytes of frames queued for one peer.
const PEER_OUTBOUND_BYTES: usize = 4 * MAX_FRAME_BYTES;
/// Bytes of frames from all validators waiting for the replica.
const GLOBAL_INBOUND_BYTES: usize = 16 * MAX_FRAME_BYTES;
pub(super) const CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
pub(super) const WRITE_TIMEOUT: Duration = Duration::from_millis(500);
/// After a failed connect, messages to that peer are dropped (not queued) for this long.
pub(super) const RECONNECT_BACKOFF: Duration = Duration::from_millis(200);
/// Abort a connection whose sent data stays unacknowledged this long (Linux `TCP_USER_TIMEOUT`).
/// Without it, a peer that vanished without a RST (partition, IP change) black-holes writes into
/// the kernel send buffer for many minutes while `write_all` keeps reporting success.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
const TCP_USER_TIMEOUT: Duration = Duration::from_secs(3);
const KEEPALIVE_IDLE: Duration = Duration::from_secs(2);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(1);
pub(super) const WORKER_POLL_INTERVAL: Duration = Duration::from_millis(50);
/// `hotstuff_rs` polls `recv` in a `yield_now` loop; wait briefly so idle nodes don't spin a core.
const RECV_WAIT: Duration = Duration::from_millis(1);
/// Most lanes per validator pair (striping S1).
pub const MAX_LANES: u8 = 16;
/// Lane `i` dials `i` times this after start, so a peer's handshakes stay under the receiver's
/// per-IP pre-authentication cap (striping O2).
pub(super) const LANE_DIAL_STAGGER: Duration = Duration::from_millis(100);

type PeerQueues = Arc<HashMap<VerifyingKey, PeerQueue>>;

/// Outbound queue for one peer and the byte budget its queued messages hold.
struct PeerQueue {
    sender: SyncSender<Outbound>,
    budget: Arc<ByteBudget>,
}

/// A plaintext message body queued for a peer and the outbound bytes it holds until written or
/// dropped, with its kind and queueing time for the send-delay histogram (8.5.3). Each worker
/// encrypts it in its own session.
pub(super) type Outbound = (Arc<Vec<u8>>, Reservation, MessageKind, Instant);

/// A received message, its authenticated origin, and the inbound bytes it holds until the
/// replica takes it.
pub(crate) type Inbound = (VerifyingKey, Message, Reservation);

/// Background threads (listener and per-peer senders) owned by a [`TcpNetwork`].
/// Dropping it stops the transport and releases the listening socket.
pub struct NetworkRuntime {
    shutdown: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Drop for NetworkRuntime {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

/// Authenticated TCP adapter implementing `hotstuff_rs::networking::network::Network`.
#[derive(Clone)]
pub struct TcpNetwork {
    local_key: VerifyingKey,
    peer_addresses: Arc<HashMap<VerifyingKey, String>>,
    peer_queues: PeerQueues,
    local_inbound: SyncSender<Inbound>,
    inbound: Arc<Mutex<Receiver<Inbound>>>,
    dropped_messages: Arc<AtomicU64>,
    rejections: Arc<TransportRejections>,
    traffic: Arc<TransportTraffic>,
}

impl TcpNetwork {
    /// Bind with numeric peer socket addresses.
    pub fn bind(
        identity: Arc<TransportIdentity>,
        address: SocketAddr,
        peer_addresses: HashMap<VerifyingKey, SocketAddr>,
    ) -> io::Result<(Self, NetworkRuntime)> {
        let peers = peer_addresses
            .into_iter()
            .map(|(key, addr)| (key, addr.to_string()))
            .collect();
        Self::bind_with_hosts(identity, address, peers)
    }

    /// Bind with `host:port` peer addresses that are resolved on every (re)connect. Only the
    /// validators in `peer_addresses` can connect or be connected to. One lane per pair.
    pub fn bind_with_hosts(
        identity: Arc<TransportIdentity>,
        address: SocketAddr,
        peer_addresses: HashMap<VerifyingKey, String>,
    ) -> io::Result<(Self, NetworkRuntime)> {
        Self::bind_with_lanes(identity, address, peer_addresses, 1)
    }

    /// As [`Self::bind_with_hosts`] with `lanes` (1..=[`MAX_LANES`]) connections per validator
    /// pair and direction. All validators of a chain must run the same number.
    pub fn bind_with_lanes(
        identity: Arc<TransportIdentity>,
        address: SocketAddr,
        peer_addresses: HashMap<VerifyingKey, String>,
        lanes: u8,
    ) -> io::Result<(Self, NetworkRuntime)> {
        if !(1..=MAX_LANES).contains(&lanes) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("p2p lanes must be within 1..={MAX_LANES}"),
            ));
        }
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        super::host_tuning::warn_on_slow_host_tcp();

        let local_key = identity.validator();
        let shutdown = Arc::new(AtomicBool::new(false));
        let dropped_messages = Arc::new(AtomicU64::new(0));
        let rejections = Arc::new(TransportRejections::default());
        let traffic = Arc::new(TransportTraffic::default());
        let (inbound_tx, inbound_rx) = mpsc::sync_channel(INBOUND_QUEUE_CAPACITY);
        let peer_addresses = Arc::new(peer_addresses);

        let mut threads = Vec::new();
        let mut queues = HashMap::new();
        for (peer, host) in peer_addresses.iter().filter(|(k, _)| **k != local_key) {
            let (tx, rx) = mpsc::sync_channel(PEER_QUEUE_CAPACITY);
            let budget = Arc::new(ByteBudget::new(PEER_OUTBOUND_BYTES));
            queues.insert(*peer, PeerQueue { sender: tx, budget });
            let stripes = Arc::new(Mutex::new(Stripes::new(rx)));
            let connected = Arc::new(AtomicUsize::new(0));
            for lane in 0..lanes {
                let worker = PeerWorker {
                    peer: *peer,
                    host: host.clone(),
                    lane,
                    identity: Arc::clone(&identity),
                    peers: Arc::clone(&peer_addresses),
                    stripes: Arc::clone(&stripes),
                    connected: Arc::clone(&connected),
                    shutdown: Arc::clone(&shutdown),
                    dropped: Arc::clone(&dropped_messages),
                    rejections: Arc::clone(&rejections),
                    traffic: Arc::clone(&traffic),
                };
                threads.push(
                    thread::Builder::new()
                        .name("tcp-peer-send".to_string())
                        .spawn(move || worker.run())?,
                );
            }
        }

        let budgets: Budgets = Arc::new(
            peer_addresses
                .keys()
                .map(|peer| (*peer, Arc::new(ByteBudget::new(PEER_INBOUND_BYTES))))
                .collect(),
        );
        let acceptor = Acceptor {
            listener,
            identity,
            peers: Arc::clone(&peer_addresses),
            inbound: inbound_tx.clone(),
            budgets,
            global_budget: Arc::new(ByteBudget::new(GLOBAL_INBOUND_BYTES)),
            reassemblers: Arc::new(
                peer_addresses
                    .keys()
                    .map(|peer| (*peer, Arc::new(Mutex::new(Reassembler::default()))))
                    .collect(),
            ),
            lanes,
            rejections: Arc::clone(&rejections),
            traffic: Arc::clone(&traffic),
            shutdown: Arc::clone(&shutdown),
        };
        threads.push(
            thread::Builder::new()
                .name("tcp-network-accept".to_string())
                .spawn(move || acceptor.run())?,
        );

        Ok((
            Self {
                local_key,
                peer_addresses,
                peer_queues: Arc::new(queues),
                local_inbound: inbound_tx,
                inbound: Arc::new(Mutex::new(inbound_rx)),
                dropped_messages,
                rejections,
                traffic,
            },
            NetworkRuntime { shutdown, threads },
        ))
    }

    /// Retrieve configured peer addresses.
    pub fn peer_addresses(&self) -> &Arc<HashMap<VerifyingKey, String>> {
        &self.peer_addresses
    }

    /// Number of outbound messages dropped (full queue, unreachable peer, encode failure).
    pub fn dropped_messages(&self) -> u64 {
        self.dropped_messages.load(Ordering::Relaxed)
    }

    /// Shared handle to the dropped-message counter, for metrics export.
    pub fn dropped_messages_counter(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.dropped_messages)
    }

    /// P2P bytes sent and received on the wire (TODO 8.5.3 I7).
    pub fn traffic(&self) -> Arc<TransportTraffic> {
        Arc::clone(&self.traffic)
    }

    /// Refused or closed connections by reason (handshake, attestation, framing, slots).
    pub fn rejections(&self) -> Arc<TransportRejections> {
        Arc::clone(&self.rejections)
    }

    fn deliver_local(&self, message: Message) {
        if self
            .local_inbound
            .try_send((self.local_key, message, Reservation::none()))
            .is_err()
        {
            self.dropped_messages.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn enqueue(&self, peer: &VerifyingKey, body: &Arc<Vec<u8>>, kind: MessageKind) {
        let Some(queue) = self.peer_queues.get(peer) else {
            return;
        };
        let Some(reservation) = Reservation::try_new(&[&queue.budget], body.len()) else {
            self.dropped_messages.fetch_add(1, Ordering::Relaxed);
            return;
        };
        // On a full queue the item (and its reservation) is dropped here.
        if queue
            .sender
            .try_send((Arc::clone(body), reservation, kind, Instant::now()))
            .is_err()
        {
            self.dropped_messages.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn encode(&self, message: &Message) -> Option<Arc<Vec<u8>>> {
        match message.try_to_vec() {
            Ok(body) if !body.is_empty() && body.len() <= MAX_FRAME_BYTES => Some(Arc::new(body)),
            _ => {
                self.dropped_messages.fetch_add(1, Ordering::Relaxed);
                None
            }
        }
    }
}

impl Network for TcpNetwork {
    fn init_validator_set(&mut self, _validators: ValidatorSet) {}

    fn update_validator_set(&mut self, _updates: ValidatorSetUpdates) {}

    fn broadcast(&mut self, message: Message) {
        if let Some(body) = self.encode(&message) {
            let kind = MessageKind::of(&message);
            for peer in self.peer_queues.keys() {
                self.enqueue(peer, &body, kind);
            }
        }
        self.deliver_local(message);
    }

    fn send(&mut self, peer: VerifyingKey, message: Message) {
        if peer == self.local_key {
            self.deliver_local(message);
        } else if let Some(body) = self.encode(&message) {
            self.enqueue(&peer, &body, MessageKind::of(&message));
        }
    }

    fn recv(&mut self) -> Option<(VerifyingKey, Message)> {
        // Dropping the reservation returns the message's bytes to its budgets.
        let (peer, message, _reservation) =
            self.inbound.lock().ok()?.recv_timeout(RECV_WAIT).ok()?;
        Some((peer, message))
    }
}

/// Make silently-dead peers (no FIN/RST) surface as I/O errors within seconds.
pub(crate) fn detect_dead_peers(stream: &TcpStream) -> io::Result<()> {
    let socket = SockRef::from(stream);
    socket.set_tcp_keepalive(
        &TcpKeepalive::new()
            .with_time(KEEPALIVE_IDLE)
            .with_interval(KEEPALIVE_INTERVAL),
    )?;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    socket.set_tcp_user_timeout(Some(TCP_USER_TIMEOUT))?;
    Ok(())
}
