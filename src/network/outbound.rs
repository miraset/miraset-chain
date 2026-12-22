//! Outbound lanes of the TCP transport (TODO 8.4.6, `docs/adr/proposal-transport-striping.md`
//! S1–S3): each lane worker owns one authenticated connection to the peer and takes the next
//! fragment of the peer's queue when it is free, so a lane slowed by loss carries less.
//!
//! A lane without a connection takes no fragments while another lane of the peer is connected,
//! and reconnects in the background. When no lane is connected, a lane dials when it takes a
//! fragment and drops fragments during the reconnect backoff, as the single connection did
//! before lanes (stale consensus messages are worth less than a fresh queue after reconnect). A fragment that fails to write marks its message failed
//! and the other lanes skip the rest of it; the receiver drops the incomplete message after its
//! reassembly timeout.

use hotstuff_rs::types::crypto_primitives::VerifyingKey;
use std::collections::{HashMap, VecDeque};
use std::io::{self, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::byte_budget::Reservation;
use super::fragments;
use super::inbound::HANDSHAKE_TIMEOUT;
use super::noise::{Session, TransportIdentity, TransportRejections, rejection_of};
use super::tcp::{
    CONNECT_TIMEOUT, LANE_DIAL_STAGGER, Outbound, RECONNECT_BACKOFF, WORKER_POLL_INTERVAL,
    WRITE_TIMEOUT, detect_dead_peers,
};
use crate::observability::TransportTraffic;
use crate::observability::send_delay::MessageKind;

/// A message being sent: holds its outbound bytes until every fragment is written or dropped.
struct InFlight {
    _reservation: Reservation,
    kind: MessageKind,
    queued: Instant,
    failed: AtomicBool,
}

struct Fragment {
    frame: Vec<u8>,
    first: bool,
    message: Arc<InFlight>,
}

/// A peer's queue and the fragments of the message its lanes are sending.
pub(crate) struct Stripes {
    queue: Receiver<Outbound>,
    current: VecDeque<Fragment>,
    next_id: u64,
}

impl Stripes {
    pub(crate) fn new(queue: Receiver<Outbound>) -> Self {
        Self {
            queue,
            current: VecDeque::new(),
            // Random start: after a restart, ids must not match the peer's old partials
            // (security review M1).
            next_id: rand::random(),
        }
    }

    /// The next fragment to send, waiting up to `wait` for a message; `Err` once the queue is
    /// closed (the transport is gone).
    fn next(&mut self, wait: Duration) -> Result<Option<Fragment>, ()> {
        if self.current.is_empty() {
            match self.queue.recv_timeout(wait) {
                Ok((body, reservation, kind, queued)) => {
                    let message = Arc::new(InFlight {
                        _reservation: reservation,
                        kind,
                        queued,
                        failed: AtomicBool::new(false),
                    });
                    let id = self.next_id;
                    self.next_id = self.next_id.wrapping_add(1);
                    self.current
                        .extend(fragments::split(id, &body).into_iter().enumerate().map(
                            |(index, frame)| Fragment {
                                frame,
                                first: index == 0,
                                message: Arc::clone(&message),
                            },
                        ));
                }
                Err(RecvTimeoutError::Timeout) => return Ok(None),
                Err(RecvTimeoutError::Disconnected) => return Err(()),
            }
        }
        Ok(self.current.pop_front())
    }
}

/// An authenticated outbound connection.
struct Connection {
    stream: TcpStream,
    session: Session,
}

/// One lane to one peer.
pub(crate) struct PeerWorker {
    pub(crate) peer: VerifyingKey,
    pub(crate) host: String,
    pub(crate) lane: u8,
    pub(crate) identity: Arc<TransportIdentity>,
    pub(crate) peers: Arc<HashMap<VerifyingKey, String>>,
    pub(crate) stripes: Arc<Mutex<Stripes>>,
    /// Lanes of this peer with a connection.
    pub(crate) connected: Arc<AtomicUsize>,
    pub(crate) shutdown: Arc<AtomicBool>,
    pub(crate) dropped: Arc<AtomicU64>,
    pub(crate) rejections: Arc<TransportRejections>,
    pub(crate) traffic: Arc<TransportTraffic>,
}

impl PeerWorker {
    pub(crate) fn run(self) {
        thread::sleep(LANE_DIAL_STAGGER * u32::from(self.lane));
        let mut connection: Option<Connection> = None;
        let mut retry_after = Instant::now();
        while !self.shutdown.load(Ordering::Acquire) {
            // While another lane carries the peer's traffic, (re)connect in the background and
            // leave the fragments to the connected lanes.
            if connection.is_none() && self.connected.load(Ordering::Acquire) > 0 {
                self.try_connect(&mut connection, &mut retry_after);
                if connection.is_none() {
                    thread::sleep(WORKER_POLL_INTERVAL);
                    continue;
                }
            }
            let fragment = match self.stripes.lock() {
                Ok(mut stripes) => match stripes.next(WORKER_POLL_INTERVAL) {
                    Ok(Some(fragment)) => fragment,
                    Ok(None) => continue,
                    Err(()) => break,
                },
                Err(_) => break,
            };
            if fragment.message.failed.load(Ordering::Acquire) {
                continue;
            }
            // No lane is connected: dial on demand; within the backoff the fragment is dropped.
            if connection.is_none() {
                self.try_connect(&mut connection, &mut retry_after);
            }
            let written = connection
                .as_mut()
                .is_some_and(|conn| self.write(conn, &fragment.frame));
            if written {
                if fragment.first {
                    let message = &fragment.message;
                    self.traffic
                        .record_send_delay(message.kind, message.queued.elapsed());
                }
                continue;
            }
            // Count each lost message once, whichever lane loses it.
            if !fragment.message.failed.swap(true, Ordering::AcqRel) {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            if connection.take().is_some() {
                self.connected.fetch_sub(1, Ordering::AcqRel);
                retry_after = Instant::now() + RECONNECT_BACKOFF;
            }
        }
        if connection.is_some() {
            self.connected.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Dial once the backoff has passed; a failure starts the next backoff.
    fn try_connect(&self, connection: &mut Option<Connection>, retry_after: &mut Instant) {
        if Instant::now() < *retry_after {
            return;
        }
        *connection = self.connect().ok();
        if connection.is_some() {
            self.connected.fetch_add(1, Ordering::AcqRel);
        } else {
            *retry_after = Instant::now() + RECONNECT_BACKOFF;
        }
    }

    /// Encrypt and write one fragment frame; a failure drops the connection.
    fn write(&self, conn: &mut Connection, frame: &[u8]) -> bool {
        let started = Instant::now();
        let written = conn.session.seal_frame(frame).and_then(|sealed| {
            conn.stream.write_all(&sealed)?;
            Ok(sealed.len())
        });
        match written {
            Ok(bytes) => {
                self.traffic.record_sent(bytes);
                true
            }
            // A failed write drops the connection, the rest of this frame and whatever the
            // peer had not yet read (8.5.3: visible, not only counted as dropped).
            Err(error) => {
                tracing::warn!(
                    address = %self.host,
                    lane = self.lane,
                    error_kind = ?error.kind(),
                    frame_bytes = frame.len(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "outbound peer write failed; reconnecting"
                );
                false
            }
        }
    }

    fn connect(&self) -> io::Result<Connection> {
        let mut last_error = io::Error::new(io::ErrorKind::NotFound, "peer address unresolved");
        for address in self.host.to_socket_addrs()? {
            match self.connect_to(address) {
                Ok(connection) => return Ok(connection),
                Err(error) => {
                    if let Some(reason) = rejection_of(&error) {
                        self.rejections.record(reason);
                        tracing::warn!(
                            reason = reason.as_str(),
                            %error,
                            %address,
                            lane = self.lane,
                            "outbound peer connection refused"
                        );
                    }
                    last_error = error;
                }
            }
        }
        Err(last_error)
    }

    fn connect_to(&self, address: SocketAddr) -> io::Result<Connection> {
        let mut stream = TcpStream::connect_timeout(&address, CONNECT_TIMEOUT)?;
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
        detect_dead_peers(&stream)?;
        let session = self.identity.initiate(
            &mut stream,
            &self.peers,
            &self.peer,
            Instant::now() + HANDSHAKE_TIMEOUT,
            self.lane,
        )?;
        stream.set_read_timeout(None)?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        Ok(Connection { stream, session })
    }
}
