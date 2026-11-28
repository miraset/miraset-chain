use super::*;
use crate::network::byte_budget::ByteBudget;
use std::sync::Arc;

const MAX: usize = 16 * 1024 * 1024;

fn reserve(budget: &Arc<ByteBudget>, bytes: &[u8]) -> Reservation {
    Reservation::try_new(&[budget], bytes.len()).unwrap()
}

fn status(
    result: Result<Option<(Vec<u8>, Reservation)>, FragmentError>,
) -> Result<Option<Vec<u8>>, FragmentError> {
    result.map(|done| done.map(|(body, _reservation)| body))
}

/// Feed `frames` (in the given order) and return the completed messages.
fn feed(
    reassembler: &mut Reassembler,
    budget: &Arc<ByteBudget>,
    frames: &[Vec<u8>],
) -> Vec<Vec<u8>> {
    let now = Instant::now();
    frames
        .iter()
        .filter_map(|frame| {
            let (header, bytes) = parse(frame, MAX).unwrap();
            status(reassembler.accept(header, bytes, reserve(budget, bytes), now)).unwrap()
        })
        .collect()
}

fn body(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

#[test]
fn test_split_and_join_at_boundary_sizes_in_any_order() {
    let budget = Arc::new(ByteBudget::new(2 * MAX));
    for len in [
        1,
        FRAGMENT_BYTES - 1,
        FRAGMENT_BYTES,
        FRAGMENT_BYTES + 1,
        3 * FRAGMENT_BYTES + 7,
        MAX,
    ] {
        let message = body(len);
        let mut frames = split(42, &message);
        assert_eq!(frames.len(), len.div_ceil(FRAGMENT_BYTES));
        assert!(frames.iter().all(|f| f.len() <= MAX_FRAGMENT_FRAME));
        frames.reverse(); // lanes deliver out of order
        let mut reassembler = Reassembler::default();
        assert_eq!(feed(&mut reassembler, &budget, &frames), vec![message]);
        assert_eq!(budget.used(), 0, "the reservations return with the message");
    }
}

#[test]
fn test_fields_that_contradict_the_length_are_refused() {
    let frames = split(1, &body(FRAGMENT_BYTES + 10));
    // Truncated header, short middle fragment, wrong count, index out of range, oversized.
    assert_eq!(parse(&frames[0][..10], MAX), Err(FragmentError::Malformed));
    assert_eq!(
        parse(&frames[0][..HEADER_BYTES + 5], MAX),
        Err(FragmentError::Malformed)
    );
    let mut wrong_count = frames[1].clone();
    wrong_count[10..12].copy_from_slice(&3u16.to_be_bytes());
    assert_eq!(parse(&wrong_count, MAX), Err(FragmentError::Malformed));
    let mut out_of_range = frames[1].clone();
    out_of_range[8..10].copy_from_slice(&2u16.to_be_bytes());
    assert_eq!(parse(&out_of_range, MAX), Err(FragmentError::Malformed));
    assert_eq!(
        parse(&frames[0], FRAGMENT_BYTES),
        Err(FragmentError::TooLarge)
    );
    let mut zero = frames[0].clone();
    zero[12..16].copy_from_slice(&0u32.to_be_bytes());
    assert_eq!(parse(&zero, MAX), Err(FragmentError::TooLarge));
}

#[test]
fn test_duplicates_and_mismatches_are_refused() {
    let budget = Arc::new(ByteBudget::new(MAX));
    let mut reassembler = Reassembler::default();
    let frames = split(7, &body(2 * FRAGMENT_BYTES + 1));
    let now = Instant::now();
    let (h0, b0) = parse(&frames[0], MAX).unwrap();
    assert_eq!(
        status(reassembler.accept(h0, b0, reserve(&budget, b0), now)),
        Ok(None)
    );
    assert_eq!(
        status(reassembler.accept(h0, b0, reserve(&budget, b0), now)),
        Err(FragmentError::Duplicate)
    );
    // Same id, a different message: its length disagrees with the first fragment's.
    let other = split(7, &body(5 * FRAGMENT_BYTES));
    let (h1, b1) = parse(&other[1], MAX).unwrap();
    assert_eq!(
        status(reassembler.accept(h1, b1, reserve(&budget, b1), now)),
        Err(FragmentError::Mismatch)
    );
    // Refused fragments returned their bytes; only the first one is held.
    assert_eq!(budget.used(), FRAGMENT_BYTES);
}

#[test]
fn test_incomplete_messages_hold_only_what_arrived_and_expire() {
    let budget = Arc::new(ByteBudget::new(MAX));
    let mut reassembler = Reassembler::new(8, Duration::from_secs(10));
    // Announces 16 MiB, sends one fragment: only that fragment's bytes are held.
    let frames = split(9, &body(MAX));
    let start = Instant::now();
    let (header, bytes) = parse(&frames[0], MAX).unwrap();
    status(reassembler.accept(header, bytes, reserve(&budget, bytes), start)).unwrap();
    assert_eq!(budget.used(), FRAGMENT_BYTES);
    assert_eq!(reassembler.expire(start + Duration::from_secs(9)), 0);
    assert_eq!(reassembler.expire(start + Duration::from_secs(10)), 1);
    assert_eq!(budget.used(), 0);
    // `clear` (the peer's last lane closed) drops the rest at once.
    let (late, late_bytes) = parse(&frames[1], MAX).unwrap();
    status(reassembler.accept(late, late_bytes, reserve(&budget, late_bytes), start)).unwrap();
    assert_eq!(budget.used(), FRAGMENT_BYTES);
    reassembler.clear();
    assert_eq!(budget.used(), 0);
}

#[test]
fn test_beyond_the_cap_the_oldest_incomplete_message_is_evicted() {
    let budget = Arc::new(ByteBudget::new(MAX));
    let mut reassembler = Reassembler::new(2, REASSEMBLY_TIMEOUT);
    let start = Instant::now();
    let messages: Vec<Vec<Vec<u8>>> = (0..3u64)
        .map(|id| split(id, &body(FRAGMENT_BYTES + 1)))
        .collect();
    for (offset, frames) in messages.iter().enumerate() {
        let (header, bytes) = parse(&frames[0], MAX).unwrap();
        let at = start + Duration::from_millis(offset as u64);
        let result = reassembler.accept(header, bytes, reserve(&budget, bytes), at);
        assert_eq!(status(result), Ok(None));
    }
    // Message 0 was evicted (its bytes returned); 1 and 2 still complete.
    assert_eq!(budget.used(), 2 * FRAGMENT_BYTES);
    for frames in &messages[1..] {
        let (header, bytes) = parse(&frames[1], MAX).unwrap();
        let done = status(reassembler.accept(header, bytes, reserve(&budget, bytes), start));
        assert_eq!(done.unwrap().map(|b| b.len()), Some(FRAGMENT_BYTES + 1));
    }
    assert_eq!(budget.used(), 0);
}

#[test]
fn test_absorbed_reservations_return_together() {
    let budget = Arc::new(ByteBudget::new(100));
    let mut held = Reservation::none();
    held.absorb(Reservation::try_new(&[&budget], 30).unwrap());
    held.absorb(Reservation::try_new(&[&budget], 20).unwrap());
    assert_eq!(budget.used(), 50);
    drop(held);
    assert_eq!(budget.used(), 0);
}
