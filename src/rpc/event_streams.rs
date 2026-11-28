//! Bounds on open `GET /v1/events/blocks` streams (security review, opencode/Kimi, 2026-11-28).
//!
//! An event stream is long-lived, outside the request timeout, and its keep-alives count as
//! traffic, so the connection idle timeout never closes it. The read rate limit charges a stream
//! once, when it opens. Without a cap, a few client addresses could open streams slowly and keep
//! them until they hold every RPC connection slot. Each stream therefore holds a slot from a
//! global pool and from its client address's share; both are returned when the stream ends.

use axum::Json;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use super::access::client_ip;
use super::server::ApiResponse;
use crate::observability::{NodeMetrics, RpcReject};

/// Most event streams open at once on one node.
pub const MAX_EVENT_STREAMS: usize = 256;
/// Most event streams one client address (IPv4, or IPv6 /64) may hold.
pub const MAX_EVENT_STREAMS_PER_CLIENT: usize = 8;
/// `Retry-After` for a refused stream, in seconds.
const RETRY_AFTER_SECS: &str = "5";

/// Open stream slots: a global pool and a count per client address.
#[derive(Debug)]
pub struct EventStreams {
    total: Arc<Semaphore>,
    per_client: Mutex<HashMap<String, usize>>,
    per_client_max: usize,
    metrics: Option<Arc<NodeMetrics>>,
}

/// Why a stream was refused.
#[derive(Debug, PartialEq, Eq)]
pub enum StreamRefusal {
    /// The node has `MAX_EVENT_STREAMS` open.
    Full,
    /// The client address holds its share.
    ClientFull,
}

/// A held slot; dropping it (the stream ended) returns it.
#[derive(Debug)]
pub struct StreamSlot {
    _permit: OwnedSemaphorePermit,
    client: String,
    streams: Arc<EventStreams>,
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        let mut counts = self.streams.lock();
        if let Some(count) = counts.get_mut(&self.client) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.client);
            }
        }
    }
}

impl EventStreams {
    pub fn new(total: usize, per_client: usize, metrics: Option<Arc<NodeMetrics>>) -> Self {
        Self {
            total: Arc::new(Semaphore::new(total)),
            per_client: Mutex::new(HashMap::new()),
            per_client_max: per_client.max(1),
            metrics,
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, usize>> {
        self.per_client
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Take a slot for `client`, or say why not. The per-client map holds at most one entry
    /// per open stream, so it is bounded by the global pool.
    pub fn try_open(self: &Arc<Self>, client: String) -> Result<StreamSlot, StreamRefusal> {
        let mut counts = self.lock();
        let held = counts.get(&client).copied().unwrap_or(0);
        if held >= self.per_client_max {
            return Err(StreamRefusal::ClientFull);
        }
        let permit = Arc::clone(&self.total)
            .try_acquire_owned()
            .map_err(|_| StreamRefusal::Full)?;
        counts.insert(client.clone(), held + 1);
        drop(counts);
        Ok(StreamSlot {
            _permit: permit,
            client,
            streams: Arc::clone(self),
        })
    }

    /// Streams open now.
    pub fn open(&self) -> usize {
        self.lock().values().sum()
    }
}

/// Middleware for the event stream: take a slot for the client address and hand it to the
/// handler (request extension), which keeps it alive as long as the stream; refuse with `429`
/// (the client's share) or `503` (the node's pool) and `Retry-After`.
pub async fn guard_events(
    State(streams): State<Arc<EventStreams>>,
    mut request: Request,
    next: Next,
) -> Response {
    match streams.try_open(client_ip(&request)) {
        Ok(slot) => {
            request.extensions_mut().insert(Arc::new(slot));
            next.run(request).await
        }
        Err(refusal) => {
            let (status, message) = match refusal {
                StreamRefusal::ClientFull => (
                    StatusCode::TOO_MANY_REQUESTS,
                    "too many event streams from this client",
                ),
                StreamRefusal::Full => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "event stream capacity reached",
                ),
            };
            if let Some(metrics) = &streams.metrics {
                metrics.record_rpc_rejected(RpcReject::EventStreamsFull);
            }
            let mut response = (status, Json(ApiResponse::<()>::err(message))).into_response();
            response.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from_static(RETRY_AFTER_SECS),
            );
            response
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_slots_are_bounded_per_client_and_in_total_and_return_on_drop() {
        let streams = Arc::new(EventStreams::new(3, 2, None));
        let a1 = streams.try_open("a".into()).unwrap();
        let _a2 = streams.try_open("a".into()).unwrap();
        assert_eq!(
            streams.try_open("a".into()).unwrap_err(),
            StreamRefusal::ClientFull
        );
        let _b1 = streams.try_open("b".into()).unwrap();
        assert_eq!(
            streams.try_open("c".into()).unwrap_err(),
            StreamRefusal::Full
        );
        assert_eq!(streams.open(), 3);
        drop(a1);
        assert_eq!(streams.open(), 2);
        let _c1 = streams.try_open("c".into()).unwrap();
        assert_eq!(
            streams.try_open("a".into()).unwrap_err(),
            StreamRefusal::Full,
            "the client's freed share does not exceed the pool"
        );
    }

    #[test]
    fn test_a_refused_client_leaves_no_entry() {
        let streams = Arc::new(EventStreams::new(1, 1, None));
        let _held = streams.try_open("a".into()).unwrap();
        assert!(streams.try_open("b".into()).is_err());
        assert_eq!(streams.lock().len(), 1);
    }
}
