//! Fragments of a message striped over a validator pair's lanes
//! (`docs/adr/proposal-transport-striping.md` S3–S4, approved 2026-11-28).
//!
//! A message is cut into fragments of `FRAGMENT_BYTES` (the last one shorter); each fragment is
//! `message_id u64 ‖ index u16 ‖ count u16 ‖ total_length u32 ‖ bytes`, sent as one frame on
//! whichever lane takes it. The layout is fully determined by `total_length`, so the receiver
//! checks every field against it: a fragment that disagrees closes its lane.
//!
//! [`Reassembler`] joins the fragments of one peer. Each fragment reserves its own bytes against
//! the inbound byte budgets before its body is read (security review 2026-11-28: reserving the
//! announced length let one 256 KiB fragment pin 16 MiB), so an incomplete message holds only
//! what was sent. It is dropped after `timeout`; beyond `max_partial` the oldest is evicted.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use super::byte_budget::Reservation;

/// Bytes of message per fragment (the last fragment carries the rest). 64 KiB measured better
/// than 256 KiB over lossy lanes (finding 55): a lane in loss recovery holds back less.
pub(crate) const FRAGMENT_BYTES: usize = 64 * 1024;
/// `message_id ‖ index ‖ count ‖ total_length`.
pub(crate) const HEADER_BYTES: usize = 8 + 2 + 2 + 4;
/// Largest frame a lane carries: one full fragment with its header.
pub(crate) const MAX_FRAGMENT_FRAME: usize = HEADER_BYTES + FRAGMENT_BYTES;
/// Incomplete messages per peer; a new one beyond it evicts the oldest (S4).
pub(crate) const MAX_PARTIAL_PER_PEER: usize = 8;
/// How long an incomplete message waits for its other fragments (S4).
pub(crate) const REASSEMBLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a fragment was refused; the lane that sent it is closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FragmentError {
    /// Shorter than a header, or fields that contradict `total_length`.
    Malformed,
    /// `total_length` above the frame limit (or zero).
    TooLarge,
    /// A later fragment disagrees with the message's first one.
    Mismatch,
    /// The same fragment twice.
    Duplicate,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub(crate) message_id: u64,
    pub(crate) index: u16,
    pub(crate) count: u16,
    pub(crate) total: u32,
}

/// Fragments needed for `total` bytes.
fn count_for(total: usize) -> usize {
    total.div_ceil(FRAGMENT_BYTES).max(1)
}

/// Cut `body` (1..=`max_total` bytes, checked by the caller) into fragment frames.
pub(crate) fn split(message_id: u64, body: &[u8]) -> Vec<Vec<u8>> {
    let count = count_for(body.len());
    let count_u16 = u16::try_from(count).expect("frame limit keeps fragment counts within u16");
    let total = u32::try_from(body.len()).expect("frame limit keeps lengths within u32");
    body.chunks(FRAGMENT_BYTES)
        .enumerate()
        .map(|(index, bytes)| {
            let mut frame = Vec::with_capacity(HEADER_BYTES + bytes.len());
            frame.extend_from_slice(&message_id.to_be_bytes());
            frame.extend_from_slice(&(index as u16).to_be_bytes());
            frame.extend_from_slice(&count_u16.to_be_bytes());
            frame.extend_from_slice(&total.to_be_bytes());
            frame.extend_from_slice(bytes);
            frame
        })
        .collect()
}

/// Header and bytes of a fragment frame, every field checked against `total_length`.
pub(crate) fn parse(frame: &[u8], max_total: usize) -> Result<(Header, &[u8]), FragmentError> {
    if frame.len() < HEADER_BYTES {
        return Err(FragmentError::Malformed);
    }
    let (head, bytes) = frame.split_at(HEADER_BYTES);
    let header = Header {
        message_id: u64::from_be_bytes(head[0..8].try_into().expect("8 bytes")),
        index: u16::from_be_bytes(head[8..10].try_into().expect("2 bytes")),
        count: u16::from_be_bytes(head[10..12].try_into().expect("2 bytes")),
        total: u32::from_be_bytes(head[12..16].try_into().expect("4 bytes")),
    };
    let total = header.total as usize;
    if total == 0 || total > max_total {
        return Err(FragmentError::TooLarge);
    }
    let (index, count) = (usize::from(header.index), usize::from(header.count));
    if count != count_for(total) || index >= count {
        return Err(FragmentError::Malformed);
    }
    let expected = if index + 1 < count {
        FRAGMENT_BYTES
    } else {
        total - (count - 1) * FRAGMENT_BYTES
    };
    if bytes.len() != expected {
        return Err(FragmentError::Malformed);
    }
    Ok((header, bytes))
}

/// An incomplete message: the fragments received so far, the bytes they hold in the inbound
/// budgets, and when the first one arrived.
struct Partial {
    header: Header,
    parts: Vec<Option<Vec<u8>>>,
    missing: usize,
    started: Instant,
    reservation: Reservation,
}

/// Joins one peer's fragments, whichever lane they arrive on. Every fragment comes with a
/// reservation of its own bytes (taken before its body was read), so an incomplete message
/// holds exactly what the peer sent, never its announced length.
pub(crate) struct Reassembler {
    partial: HashMap<u64, Partial>,
    max_partial: usize,
    timeout: Duration,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new(MAX_PARTIAL_PER_PEER, REASSEMBLY_TIMEOUT)
    }
}

impl Reassembler {
    pub(crate) fn new(max_partial: usize, timeout: Duration) -> Self {
        Self {
            partial: HashMap::new(),
            max_partial,
            timeout,
        }
    }

    /// Drop incomplete messages older than the timeout (their reservations return). Returns
    /// how many were dropped.
    pub(crate) fn expire(&mut self, now: Instant) -> usize {
        let timeout = self.timeout;
        let before = self.partial.len();
        self.partial
            .retain(|_, p| now.saturating_duration_since(p.started) < timeout);
        before - self.partial.len()
    }

    /// Drop every incomplete message (the peer's last lane closed).
    pub(crate) fn clear(&mut self) {
        self.partial.clear();
    }

    /// Take one checked fragment with the reservation of its bytes. Returns the whole message
    /// and the reservation of all its fragments once complete. A new message beyond
    /// `max_partial` evicts the oldest incomplete one (a sender that gave up on a message
    /// cannot tell the receiver, so this must not close the lane).
    pub(crate) fn accept(
        &mut self,
        header: Header,
        bytes: &[u8],
        reservation: Reservation,
        now: Instant,
    ) -> Result<Option<(Vec<u8>, Reservation)>, FragmentError> {
        let Some(partial) = self.partial.get_mut(&header.message_id) else {
            if header.count == 1 {
                return Ok(Some((bytes.to_vec(), reservation)));
            }
            self.start(header, bytes, reservation, now);
            return Ok(None);
        };
        if partial.header.count != header.count || partial.header.total != header.total {
            return Err(FragmentError::Mismatch);
        }
        let index = usize::from(header.index);
        if partial.parts[index].is_some() {
            return Err(FragmentError::Duplicate);
        }
        partial.parts[index] = Some(bytes.to_vec());
        partial.reservation.absorb(reservation);
        partial.missing -= 1;
        if partial.missing > 0 {
            return Ok(None);
        }
        let done = self
            .partial
            .remove(&header.message_id)
            .expect("present: just updated");
        let mut body = Vec::with_capacity(done.header.total as usize);
        for part in done.parts.into_iter().flatten() {
            body.extend_from_slice(&part);
        }
        Ok(Some((body, done.reservation)))
    }

    fn start(&mut self, header: Header, bytes: &[u8], reservation: Reservation, now: Instant) {
        if self.partial.len() >= self.max_partial
            && let Some(oldest) = self
                .partial
                .iter()
                .min_by_key(|(_, p)| p.started)
                .map(|(id, _)| *id)
        {
            self.partial.remove(&oldest);
        }
        let mut parts = vec![None; usize::from(header.count)];
        parts[usize::from(header.index)] = Some(bytes.to_vec());
        self.partial.insert(
            header.message_id,
            Partial {
                header,
                parts,
                missing: usize::from(header.count) - 1,
                started: now,
                reservation,
            },
        );
    }
}

#[cfg(test)]
#[path = "fragments_tests.rs"]
mod tests;
