//! MIRASET PATCH #22 regression tests (`MIRASET_PATCHES.md`): an advertised PC for a block we do
//! not hold, at least two views above our highest PC, starts a sync at once.

use super::*;

#[test]
fn test_a_missed_certified_block_triggers_sync() {
    // 8.5.3 trace: highest PC at view 46, block of view 47 never arrived, PC of view 48 advertised.
    assert!(misses_certified_blocks(48, false, 46));
    assert!(misses_certified_blocks(60, false, 46));
}

#[test]
fn test_a_pc_one_view_ahead_of_its_proposal_does_not_trigger_sync() {
    assert!(!misses_certified_blocks(47, false, 46));
}

#[test]
fn test_a_known_or_older_block_does_not_trigger_sync() {
    assert!(!misses_certified_blocks(48, true, 46));
    assert!(!misses_certified_blocks(40, false, 46));
    assert!(!misses_certified_blocks(46, false, 46));
}

#[test]
fn test_view_arithmetic_does_not_overflow() {
    assert!(!misses_certified_blocks(u64::MAX, false, u64::MAX));
    assert!(misses_certified_blocks(u64::MAX, false, u64::MAX - 2));
}

#[test]
fn test_gap_sync_is_spaced_from_the_end_of_the_last_one_and_never_repeats_a_block() {
    let ended = Instant::now();
    let a = CryptoHash::new([1; 32]);
    let b = CryptoHash::new([2; 32]);
    assert!(gap_sync_allowed(None, &a, ended, MIN_GAP_SYNC_INTERVAL));
    let last = (ended, a);
    // Another block, but too soon after the last session ended.
    assert!(!gap_sync_allowed(
        Some(&last),
        &b,
        ended + Duration::from_millis(500),
        MIN_GAP_SYNC_INTERVAL
    ));
    assert!(gap_sync_allowed(
        Some(&last),
        &b,
        ended + MIN_GAP_SYNC_INTERVAL,
        MIN_GAP_SYNC_INTERVAL
    ));
    // The same block never again through this trigger.
    assert!(!gap_sync_allowed(
        Some(&last),
        &a,
        ended + Duration::from_secs(60),
        MIN_GAP_SYNC_INTERVAL
    ));
}

#[test]
fn test_gap_sync_backs_off_while_the_replica_stays_behind() {
    let max = Duration::from_secs(6);
    let mut interval = MIN_GAP_SYNC_INTERVAL;
    let mut seen = Vec::new();
    for _ in 0..5 {
        interval = next_gap_interval(interval, false, Duration::ZERO, max);
        seen.push(interval.as_secs());
    }
    assert_eq!(seen, vec![2, 4, 6, 6, 6]);
    assert_eq!(
        next_gap_interval(interval, true, Duration::ZERO, max),
        MIN_GAP_SYNC_INTERVAL
    );
    // A longer interval holds a sync back until it has passed.
    let ended = Instant::now();
    let (a, b) = (CryptoHash::new([1; 32]), CryptoHash::new([2; 32]));
    let last = (ended, a);
    assert!(!gap_sync_allowed(
        Some(&last),
        &b,
        ended + Duration::from_secs(3),
        Duration::from_secs(4)
    ));
    assert!(gap_sync_allowed(
        Some(&last),
        &b,
        ended + Duration::from_secs(4),
        Duration::from_secs(4)
    ));
}

#[test]
fn test_gap_interval_never_drops_below_the_minimum() {
    assert_eq!(
        next_gap_interval(
            MIN_GAP_SYNC_INTERVAL,
            false,
            Duration::ZERO,
            Duration::from_millis(100)
        ),
        MIN_GAP_SYNC_INTERVAL
    );
}

#[test]
fn test_gap_sync_spacing_bounds_the_share_of_time_in_sessions() {
    let max = Duration::from_secs(6);
    // A 1.2 s session that fetched the block still waits 4.8 s before the next one.
    assert_eq!(
        next_gap_interval(
            MIN_GAP_SYNC_INTERVAL,
            true,
            Duration::from_millis(1200),
            max
        ),
        Duration::from_millis(4800)
    );
    assert_eq!(
        next_gap_interval(MIN_GAP_SYNC_INTERVAL, true, Duration::from_secs(5), max),
        max
    );
}

#[test]
fn test_a_quiet_spell_resets_the_gap_sync_spacing() {
    let four = Duration::from_secs(4);
    assert_eq!(
        effective_gap_interval(four, Some(Duration::from_secs(8))),
        four
    );
    assert_eq!(
        effective_gap_interval(four, Some(Duration::from_secs(9))),
        MIN_GAP_SYNC_INTERVAL
    );
    assert_eq!(effective_gap_interval(four, None), MIN_GAP_SYNC_INTERVAL);
}
