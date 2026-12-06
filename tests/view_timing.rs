//! Pacemaker view timing with one crashed validator (TODO 8.5.2 lead F2; 8.5.3 finding 10).
//!
//! Five equal-power validators on the in-memory hub; validator 4 never starts, so every fifth
//! view has a dead leader. Inside a pacemaker epoch, views have absolute deadlines (epoch
//! start plus k × `max_view_time`), so the dead leader's view waits out the slack the fast views
//! before it saved. Measured 2026-11-12 with 1 s views: longest commit gap 5.0 s with `epoch_length`
//! 10 (the old default), 2.05 s with 1. Owner decision 2026-11-12: default 1.
//!
//! The empty-block heartbeat is off here, so only the pacemaker is measured. With it on, an idle
//! chain needs three heartbeat-spaced blocks to commit again after the dead view (3.5 s gap
//! measured 2026-11-13 with a 0.5 s heartbeat); nothing is waiting then, and blocks with work
//! are proposed at once (`tests/empty_block_heartbeat.rs`).

use miraset_chain::core::types::ProtocolParams;
use miraset_chain::crypto::PqSigningKey;
use miraset_chain::mempool::Mempool;
use miraset_chain::network::{ChannelNetwork, ChannelNetworkHub};
use miraset_chain::node::{
    DEFAULT_EPOCH_LENGTH, MirasetNode, NodeConfig, init_genesis_with_params,
};
use miraset_chain::storage::MemKVStore;
use std::thread;
use std::time::{Duration, Instant};

const VALIDATORS: usize = 5;
const CRASHED: usize = 4;
const VIEW_TIME: Duration = Duration::from_millis(1_000);
const WARMUP: Duration = Duration::from_secs(3);
const OBSERVE: Duration = Duration::from_secs(25);
const SAMPLE: Duration = Duration::from_millis(20);
const OLD_EPOCH_LENGTH: u32 = 10;
const SEED: u8 = 10;
/// Bound for the default: one dead view, a timeout certificate, and the views the 3-chain
/// commit rule needs to recover.
const MAX_GAP_DEFAULT: Duration = Duration::from_millis(3_500);

/// Longest time validator 0's committed height stood still during the observation window.
fn longest_commit_gap(epoch_length: u32, seed: u8) -> Duration {
    let keys: Vec<PqSigningKey> = (0..VALIDATORS as u8)
        .map(|i| PqSigningKey::from_seed(&[seed + i; 32]))
        .collect();
    let validators: Vec<_> = keys.iter().map(|k| (k.public_key().clone(), 1)).collect();
    let hub = ChannelNetworkHub::new();
    let nodes: Vec<_> = keys
        .iter()
        .take(CRASHED)
        .map(|key| {
            let kv = MemKVStore::new();
            let params = ProtocolParams {
                consensus_epoch_length: epoch_length,
                ..ProtocolParams::default()
            };
            let config_chain = NodeConfig::devnet(key.clone()).chain_id;
            init_genesis_with_params(kv.clone(), config_chain, &validators, &[], &params);
            let config = NodeConfig {
                max_view_time: VIEW_TIME,
                epoch_length,
                empty_block_interval: Duration::ZERO,
                ..NodeConfig::devnet(key.clone())
            };
            let network = ChannelNetwork::new(key.public_key().validator_id(), hub.clone());
            MirasetNode::start(config, kv, network, Mempool::new())
        })
        .collect();

    thread::sleep(WARMUP);
    let height = || nodes[0].highest_committed_height().unwrap_or(0);
    let start = Instant::now();
    let mut last_height = height();
    let mut last_change = start;
    let mut longest = Duration::ZERO;
    while start.elapsed() < OBSERVE {
        thread::sleep(SAMPLE);
        let now_height = height();
        let now = Instant::now();
        if now_height != last_height {
            longest = longest.max(now - last_change);
            last_height = now_height;
            last_change = now;
        }
    }
    longest = longest.max(Instant::now() - last_change);
    assert!(last_height > 0, "nothing committed");
    longest
}

#[test]
fn test_default_epoch_length_bounds_commit_gaps_with_a_crashed_leader() {
    // Same keys for both runs, so the dead leader sits at the same view positions.
    let default_gap = longest_commit_gap(DEFAULT_EPOCH_LENGTH, SEED);
    let old_gap = longest_commit_gap(OLD_EPOCH_LENGTH, SEED);
    eprintln!(
        "max_view_time={VIEW_TIME:?}: longest commit gap {default_gap:?} with epoch_length \
         {DEFAULT_EPOCH_LENGTH}, {old_gap:?} with {OLD_EPOCH_LENGTH}"
    );
    assert!(
        default_gap < MAX_GAP_DEFAULT,
        "default epoch length stalled {default_gap:?}"
    );
    assert!(
        old_gap > MAX_GAP_DEFAULT,
        "epoch length {OLD_EPOCH_LENGTH} no longer shows the accumulated-slack stall ({old_gap:?})"
    );
}

/// TODO 8.5.2 F2: a node refuses a pacemaker epoch length that differs from its genesis.
#[test]
fn test_node_refuses_epoch_length_that_differs_from_genesis() {
    let key = PqSigningKey::from_seed(&[90u8; 32]);
    let kv = MemKVStore::new();
    let config = NodeConfig {
        epoch_length: OLD_EPOCH_LENGTH,
        ..NodeConfig::devnet(key.clone())
    };
    init_genesis_with_params(
        kv.clone(),
        config.chain_id,
        &[(key.public_key().clone(), 1)],
        &[],
        &ProtocolParams::default(),
    );
    let hub = ChannelNetworkHub::new();
    let result = MirasetNode::try_start(
        config,
        kv,
        ChannelNetwork::new(key.public_key().validator_id(), hub),
        Mempool::new(),
    );
    let Err(error) = result else {
        panic!("node started with an epoch length its genesis does not have");
    };
    assert!(error.contains("consensus_epoch_length"), "{error}");
}
