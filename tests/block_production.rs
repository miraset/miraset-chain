//! Block production selects mempool candidates greedily and in linear work (TODO 8.5.3 finding
//! b, PRD R04): each candidate is kept if it applies on top of those kept before it, and a full
//! mempool no longer makes a leader miss its views.

use miraset_chain::core::types::{NetworkId, Transaction};
use miraset_chain::crypto::PqSigningKey;
use miraset_chain::mempool::{InsertError, Mempool};
use miraset_chain::network::{ChannelNetwork, ChannelNetworkHub};
use miraset_chain::node::{
    MirasetNode, NodeConfig, UNSALTED_GENESIS, init_genesis_with_params, network_id_for,
};

mod common;
use common::pocc::Pocc;
use miraset_chain::storage::MemKVStore;
use sha2::{Digest, Sha256};
use std::thread;
use std::time::{Duration, Instant};

/// `NodeConfig`'s default chain id.
const TEST_CHAIN_ID: u64 = 1337;

const VIEW_TIME: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(20);
const BALANCE: u64 = 1_000_000;
/// One full block's worth of transfers from one sender (the producer takes up to 100).
const FULL_BLOCK_TXS: u64 = 100;
/// Debug build, one validator: the quadratic producer needed minutes for this; linear needs
/// well under a second of work per block.
const FULL_MEMPOOL_DEADLINE: Duration = Duration::from_secs(20);

fn key(seed: u8) -> PqSigningKey {
    PqSigningKey::from_seed(&[seed; 32])
}

fn address(key: &PqSigningKey) -> String {
    key.address()
}

/// A hybrid account key (transactions); `key` makes validator keys.
fn account(seed: u8) -> PqSigningKey {
    PqSigningKey::from_seed(&[seed; 32])
}

fn transfer(net: NetworkId, from: &PqSigningKey, nonce: u64, to: &str, amount: u64) -> Transaction {
    let mut tx = Transaction::new(address(from), nonce, to, amount, 1);
    tx.sign_with(from, net, true);
    tx
}

/// Genesis of `start`: the fixture parties plus `accounts`, one validator (seed 40).
fn genesis_accounts<'a>(
    parties: &'a [(String, u64)],
    accounts: &[(&'a str, u64)],
) -> Vec<(&'a str, u64)> {
    let mut all: Vec<(&str, u64)> = parties.iter().map(|(a, b)| (a.as_str(), *b)).collect();
    all.extend_from_slice(accounts);
    all
}

/// The network `start(accounts, ..)` runs: what its transactions must be signed for.
fn network(accounts: &[(&str, u64)]) -> NetworkId {
    let pocc = Pocc::default();
    let parties = pocc.genesis_accounts();
    network_id_for(
        TEST_CHAIN_ID,
        &UNSALTED_GENESIS,
        &[(key(40).public_key().clone(), 1)],
        &genesis_accounts(&parties, accounts),
        &pocc.params(),
    )
}

/// A fixture `Pocc` signing for `network(accounts)`.
fn pocc_for(accounts: &[(&str, u64)]) -> Pocc {
    Pocc {
        network: network(accounts),
        ..Pocc::default()
    }
}

fn start(accounts: &[(&str, u64)], mempool: Mempool) -> MirasetNode<MemKVStore, ChannelNetwork> {
    let validator = key(40);
    let vk = validator.public_key().validator_id();
    let kv = MemKVStore::new();
    let pocc = Pocc::default();
    let parties = pocc.genesis_accounts();
    let all = genesis_accounts(&parties, accounts);
    init_genesis_with_params(
        kv.clone(),
        TEST_CHAIN_ID,
        &[(validator.public_key().clone(), 1)],
        &all,
        &pocc.params(),
    );
    let config = NodeConfig {
        max_view_time: VIEW_TIME,
        ..NodeConfig::devnet(validator)
    };
    MirasetNode::start(
        config,
        kv,
        ChannelNetwork::new(vk, ChannelNetworkHub::new()),
        mempool,
    )
}

fn wait(deadline: Duration, what: &str, mut done: impl FnMut() -> bool) -> Duration {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < deadline, "timed out: {what}");
        thread::sleep(POLL);
    }
    start.elapsed()
}

#[test]
fn test_full_mempool_is_finalized_quickly() {
    let alice = account(41);
    let alice_addr = address(&alice);
    let accounts = [(alice_addr.as_str(), BALANCE)];
    let net = network(&accounts);
    let mempool = Mempool::new();
    for nonce in 0..FULL_BLOCK_TXS * 2 {
        assert!(
            mempool
                .insert_tx(transfer(net, &alice, nonce, "bob", 1))
                .is_ok()
        );
    }
    let node = start(&accounts, mempool);

    let took = wait(FULL_MEMPOOL_DEADLINE, "two full blocks committed", || {
        node.get_account(&alice_addr).map(|a| a.nonce) == Some(FULL_BLOCK_TXS * 2)
    });
    assert_eq!(
        node.get_account("bob").map(|a| a.balance),
        Some(FULL_BLOCK_TXS * 2)
    );
    eprintln!("{} transfers finalized in {took:?}", FULL_BLOCK_TXS * 2);
}

#[test]
fn test_greedy_selection_keeps_valid_candidates_and_skips_invalid_ones() {
    let alice = account(42);
    let carol = account(43);
    let dave = account(44);
    let forger = account(45);
    let (alice_addr, carol_addr, dave_addr) = (address(&alice), address(&carol), address(&dave));
    let accounts = [
        (alice_addr.as_str(), 1_000),
        (carol_addr.as_str(), 1_000),
        (dave_addr.as_str(), 100),
    ];
    let net = network(&accounts);

    let mempool = Mempool::new();
    // Alice: nonces 0..5 apply in order; the pool refuses nonce 7 (it would leave a gap).
    for nonce in 0..5 {
        assert!(
            mempool
                .insert_tx(transfer(net, &alice, nonce, "bob", 10))
                .is_ok()
        );
    }
    assert_eq!(
        mempool.insert_tx(transfer(net, &alice, 7, "bob", 10)),
        Err(InsertError::NonceGap)
    );
    // Carol: signed by someone else (forged sender).
    let mut forged = Transaction::new(&carol_addr, 0, "bob", 10, 1);
    forged.sign_with(&forger, net, true);
    assert!(mempool.insert_tx(forged).is_ok());
    // Dave: first transfer spends almost everything, the second cannot be funded after it.
    assert!(
        mempool
            .insert_tx(transfer(net, &dave, 0, "bob", 90))
            .is_ok()
    );
    assert!(
        mempool
            .insert_tx(transfer(net, &dave, 1, "bob", 90))
            .is_ok()
    );
    // Receipts: one valid; one whose client did not confirm delivery.
    // Receipts (fixture coordinator and worker, registered in the same block): one valid; one
    // whose client did not confirm delivery.
    let pocc = pocc_for(&accounts);
    assert!(mempool.insert_tx(pocc.register(0)).is_ok());
    // Alice's nonce 5 locks escrow for task-ok (applied before receipts).
    assert!(
        mempool
            .insert_tx(pocc.reserve(&alice, 5, "task-ok", 10, 5))
            .is_ok()
    );

    let node = start(&accounts, mempool);
    // The epoch is dated by the first block. Receipts built before that are older than it.
    wait(FULL_MEMPOOL_DEADLINE, "epoch dated", || {
        node.get_current_epoch()
            .is_some_and(|epoch| epoch.start_timestamp > 0)
    });
    let pocc = pocc_for(&accounts);
    let settled = pocc.receipt("task-ok", &alice_addr, 5);
    let mut unconfirmed = pocc.receipt("task-unconfirmed", &alice_addr, 5);
    unconfirmed.client_confirmed = false;
    pocc.sign(&mut unconfirmed);
    assert!(node.mempool().insert_receipt(settled).is_ok());
    assert!(node.mempool().insert_receipt(unconfirmed).is_ok());
    wait(FULL_MEMPOOL_DEADLINE, "valid candidates committed", || {
        node.has_task("task-ok")
            && node.get_account(&alice_addr).map(|a| a.nonce) == Some(6)
            && node.get_account(&dave_addr).map(|a| a.nonce) == Some(1)
    });
    // A few more blocks: the invalid candidates must still not apply.
    let height = node.highest_committed_height().unwrap();
    wait(FULL_MEMPOOL_DEADLINE, "more blocks", || {
        node.highest_committed_height().unwrap() >= height + 3
    });

    assert_eq!(
        node.get_account(&alice_addr).unwrap().nonce,
        6,
        "gap kept out"
    );
    assert_eq!(
        node.get_account(&carol_addr).unwrap().nonce,
        0,
        "forged kept out"
    );
    let dave_acc = node.get_account(&dave_addr).unwrap();
    assert_eq!(
        (dave_acc.nonce, dave_acc.balance),
        (1, 9),
        "unfunded kept out"
    );
    assert!(!node.is_task_settled("task-unconfirmed"));
    // bob: 5 × 10 from alice + 90 from dave.
    assert_eq!(node.get_account("bob").unwrap().balance, 140);
}

/// TODO 8.4.3: chains that cannot apply must not keep a valid transaction out of every block,
/// whatever they pay, and however many there are. 500 senders offer a high fee at a nonce their account has not reached
/// (as a chain left over from another node's commits would); an honest low-fee transfer must
/// still commit.
#[test]
fn test_unappliable_high_fee_chains_do_not_crowd_out_valid_transactions() {
    let alice = account(47);
    let alice_addr = address(&alice);
    let accounts = [(alice_addr.as_str(), BALANCE)];
    let net = network(&accounts);
    let mempool = Mempool::new();
    for seed in 0..500u32 {
        let bytes = Sha256::digest(seed.to_be_bytes());
        let squatter = PqSigningKey::from_seed(&bytes.into());
        let mut tx = Transaction::new(address(&squatter), 1, "bob", 1, 1_000);
        tx.sign_with(&squatter, net, true);
        assert!(mempool.insert_tx(tx).is_ok());
    }
    assert!(
        mempool
            .insert_tx(transfer(net, &alice, 0, "bob", 7))
            .is_ok()
    );

    let node = start(&accounts, mempool);
    wait(FULL_MEMPOOL_DEADLINE, "honest transfer committed", || {
        node.get_account("bob").map(|a| a.balance) == Some(7)
    });
}

/// Review finding N1 (TODO 8.4.3): transactions that pass admission but fail execution (here a
/// malformed system payload) must leave the pool instead of failing in every block, so many
/// high-fee ones cannot exhaust the producer's failure budget and keep a valid transaction out.
#[test]
fn test_candidates_that_fail_execution_are_evicted_and_do_not_block_progress() {
    let alice = account(48);
    let alice_addr = address(&alice);
    let squatters: Vec<PqSigningKey> = (0..300u32)
        .map(|seed| PqSigningKey::from_seed(&Sha256::digest((seed + 1_000).to_be_bytes()).into()))
        .collect();
    let addresses: Vec<String> = squatters.iter().map(address).collect();
    let mut accounts: Vec<(&str, u64)> = addresses.iter().map(|a| (a.as_str(), 10_000)).collect();
    accounts.push((alice_addr.as_str(), BALANCE));
    let net = network(&accounts);

    let mempool = Mempool::new();
    for squatter in &squatters {
        let mut tx = Transaction::new(address(squatter), 0, "system:worker_registry", 1, 1_000);
        tx.payload = b"not a worker action".to_vec();
        tx.sign_with(squatter, net, true);
        assert!(mempool.insert_tx(tx).is_ok());
    }
    assert!(
        mempool
            .insert_tx(transfer(net, &alice, 0, "bob", 7))
            .is_ok()
    );

    let node = start(&accounts, mempool.clone());
    wait(FULL_MEMPOOL_DEADLINE, "honest transfer committed", || {
        node.get_account("bob").map(|a| a.balance) == Some(7)
    });
    wait(FULL_MEMPOOL_DEADLINE, "failed candidates evicted", || {
        mempool.tx_count() == 0
    });
    assert!(
        addresses
            .iter()
            .all(|a| node.get_account(a).map(|acc| acc.nonce) == Some(0))
    );
}

/// Execution edge cases after the all-or-nothing rewrite (8 MiB blocks, 2026-11-13): a
/// self-transfer keeps the amount and pays only the fee; a `system:` module without a payload
/// is an ordinary recipient; a failing system call leaves its sender untouched (it is tried on
/// a copy of the block state) while the sender's other candidates are dropped with it.
#[test]
fn test_self_transfer_plain_system_recipient_and_failed_system_call() {
    let frank = account(46);
    let erin = account(47);
    let (frank_addr, erin_addr) = (address(&frank), address(&erin));
    let accounts = [(frank_addr.as_str(), 1_000), (erin_addr.as_str(), 1_000)];
    let net = network(&accounts);
    let mempool = Mempool::new();
    assert!(
        mempool
            .insert_tx(transfer(net, &frank, 0, &frank_addr, 300))
            .is_ok()
    );
    assert!(
        mempool
            .insert_tx(transfer(net, &frank, 1, "system:worker_registry", 50))
            .is_ok()
    );
    // An allowance must carry amount 0; this one fails inside the system call, after the
    // sender's nonce and fee were already applied on the trial copy.
    let mut bad_allowance = Transaction::new(&erin_addr, 0, "system:allowance", 5, 1);
    bad_allowance.sign_with(&erin, net, true);
    assert!(mempool.insert_tx(bad_allowance).is_ok());

    let node = start(&accounts, mempool);
    wait(FULL_MEMPOOL_DEADLINE, "frank's transfers committed", || {
        node.get_account(&frank_addr).map(|a| a.nonce) == Some(2)
    });
    let height = node.highest_committed_height().unwrap();
    wait(FULL_MEMPOOL_DEADLINE, "more blocks", || {
        node.highest_committed_height().unwrap() >= height + 3
    });

    // 1 000 − 1 (fee, self-transfer) − 50 − 1.
    assert_eq!(node.get_account(&frank_addr).unwrap().balance, 948);
    assert_eq!(
        node.get_account("system:worker_registry").unwrap().balance,
        50
    );
    let erin_acc = node.get_account(&erin_addr).unwrap();
    assert_eq!((erin_acc.nonce, erin_acc.balance), (0, 1_000));
}

/// The verified-signature cache (TODO 8.5.3 stress test 3 finding 29) records a transaction at
/// RPC admission only once it is pooled: refused submissions leave nothing behind.
#[test]
fn test_admission_records_signatures_only_for_pooled_transactions() {
    let gina = account(48);
    let gina_addr = address(&gina);
    let node = start(&[(gina_addr.as_str(), 100)], Mempool::new());
    let net = node.network_id();
    let cache = node.mempool().signature_cache();

    let unfunded = transfer(net, &gina, 0, "bob", 1_000);
    assert!(node.submit_transaction(unfunded.clone()).is_err());
    let mut forged = transfer(net, &gina, 0, "bob", 1);
    forged.amount += 1;
    assert!(node.submit_transaction(forged).is_err());
    assert!(cache.is_empty(), "refused submissions are not recorded");

    let ok = transfer(net, &gina, 0, "bob", 10);
    node.submit_transaction(ok.clone()).expect("admitted");
    assert_eq!(
        cache.contains_each(&[
            ok.verified_digest(net, None),
            unfunded.verified_digest(net, None)
        ]),
        [true, false]
    );
}
