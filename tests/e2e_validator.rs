//! End-to-end: the real `miraset-chain` validator binary as a separate process (TODO 8.3.2).
//!
//! Each test creates a one-validator devnet with `devnet-init`, runs the binary on free local
//! ports, observes it only through HTTP (`/v1/health`, `/v1/blocks/latest`) and its log output, and
//! crashes it with SIGKILL (no graceful shutdown).
//!
//! Not covered here: the exit-code-3 safety halt. It needs an injected guard or storage fault,
//! which the production binary deliberately does not expose. It is covered in-process by
//! `tests/vote_safety.rs` (T5) and `tests/consensus_panic_halt.rs`.

mod common;

use common::e2e::*;
use std::fs;
use std::time::Duration;

#[test]
fn test_e2e_guard_survives_sigkill_and_chain_continues() {
    let mut v = Validator::init();
    let first = v.start(&[]);
    wait_healthy_with_height(&v, &first, MIN_HEIGHT_BEFORE_CRASH, STARTUP_TIMEOUT);
    assert_exists(&v.guard_file());
    let height_before = latest_height(v.rpc).unwrap();
    let first_log = first.kill();
    assert_eq!(
        last_signed_view(&first_log),
        None,
        "fresh guard has no record"
    );

    let second = v.start(&[]);
    wait_healthy_with_height(&v, &second, height_before + 1, STARTUP_TIMEOUT);
    let view = last_signed_view(&second.log_text()).expect("banner shows last signed view");
    assert!(view > 0, "guard kept the votes signed before SIGKILL");
    assert!(!second.log_text().contains("SAFETY HALT"));
}

#[test]
fn test_e2e_missing_guard_with_chain_data_refuses_start_until_init() {
    let mut v = Validator::init();
    let first = v.start(&[]);
    wait_healthy_with_height(&v, &first, MIN_HEIGHT_BEFORE_CRASH, STARTUP_TIMEOUT);
    first.kill();
    fs::remove_file(v.guard_file()).expect("delete guard");

    let mut refused = v.start(&[]);
    let status = refused
        .wait_exit(STARTUP_TIMEOUT)
        .expect("validator must exit instead of running without its guard");
    assert_eq!(status.code(), Some(1));
    let log = refused.log_text();
    assert!(log.contains("signing guard not found"), "{log}");
    assert!(log.contains("--init-signing-guard"), "{log}");
    assert!(
        !v.guard_file().exists(),
        "refused start must not create a guard"
    );

    let initialized = v.start(&["--init-signing-guard"]);
    let height = latest_height_after_start(&v, &initialized);
    wait_healthy_with_height(&v, &initialized, height + 1, STARTUP_TIMEOUT);
    assert_exists(&v.guard_file());
}

/// Key custody D4: the running validator has a zero core limit and is not dumpable, so other
/// processes of the same user cannot read its memory or environment through `/proc`.
#[cfg(target_os = "linux")]
#[test]
fn test_e2e_validator_process_is_hardened() {
    let mut v = Validator::init();
    let run = v.start(&[]);
    wait_healthy_with_height(&v, &run, 1, STARTUP_TIMEOUT);
    let pid = run.child.id();

    let limits = fs::read_to_string(format!("/proc/{pid}/limits")).expect("limits readable");
    let core = limits
        .lines()
        .find(|line| line.starts_with("Max core file size"))
        .expect("core limit line");
    assert_eq!(
        core.split_whitespace().skip(4).take(2).collect::<Vec<_>>(),
        ["0", "0"],
        "{core}"
    );

    // A non-dumpable process's /proc entries belong to root, so even its own user cannot read
    // its environment or memory. Root bypasses this, so only assert as a normal user.
    if miraset_chain::keys::effective_uid() != 0 {
        let environ = fs::read(format!("/proc/{pid}/environ"));
        assert!(
            environ.is_err(),
            "same-user process could read the validator's environment"
        );
    }
}

/// A lone validator (n = 1, so f = 0) whose chain data is wiped while its guard is kept: a fresh
/// chain from genesis would finalize different blocks at heights it already finalized. Its guard
/// refuses those votes, first as stale views and then below its lock floor (TODO 8.5.2; owner
/// decision 2026-11-12: fail closed), without halting. Bringing the chain data back recovers it.
#[test]
fn test_e2e_wiped_chain_data_with_guard_kept_refuses_fork_until_data_is_back() {
    let mut v = Validator::init();
    let first = v.start(&[]);
    wait_healthy_with_height(&v, &first, MIN_HEIGHT_BEFORE_CRASH, STARTUP_TIMEOUT);
    first.kill();
    let backup = v.data_dir().with_extension("chain-backup");
    fs::copy(v.chain_file(), &backup).expect("copy chain data");
    fs::remove_file(v.chain_file()).expect("wipe chain data");

    let wiped = v.start(&[]);
    let mut banner = String::new();
    wait_for("startup banner", STARTUP_TIMEOUT, &wiped, || {
        banner = wiped.log_text();
        banner.contains("last signed view")
    });
    let guard_view = last_signed_view(&banner).expect("guard record kept across the wipe");
    assert!(guard_view > 0);

    wait_for(
        "vote refused below the lock floor",
        RECOVERY_TIMEOUT,
        &wiped,
        || wiped.log_text().contains("below lock floor"),
    );
    let log = wiped.log_text();
    assert!(!log.contains("SAFETY HALT"), "{log}");
    assert_eq!(
        health(v.rpc).map(|(code, _)| code),
        Some(200),
        "guard refusals must not halt"
    );
    assert_eq!(
        latest_height(v.rpc).unwrap_or(0),
        0,
        "the wiped validator finalized a fork of its own history"
    );
    wiped.kill();

    // Recovery: put the chain data back; the validator continues its own history.
    fs::copy(&backup, v.chain_file()).expect("restore chain data");
    let restored = v.start(&[]);
    wait_healthy_with_height(&v, &restored, MIN_HEIGHT_BEFORE_CRASH + 1, RECOVERY_TIMEOUT);
    let log = restored.log_text();
    assert!(!log.contains("SAFETY HALT"), "{log}");
}

/// A data directory of an older version is refused as such. The genesis usually changed with the
/// version, so the signing guard does not match either; that must not hide the real reason.
#[test]
fn test_e2e_a_data_directory_of_an_older_version_is_refused_by_name() {
    use miraset_chain::storage::{
        RedbKVStore, STORAGE_SCHEMA_VERSION, read_recovery_metadata, write_recovery_metadata,
    };
    let mut v = Validator::init();
    let mut run = v.start(&["--init-signing-guard", "--shutdown-drain-ms", "0"]);
    wait_healthy_with_height(&v, &run, 2, STARTUP_TIMEOUT);
    sigterm(run.child.id());
    assert!(run.wait_exit(Duration::from_secs(20)).unwrap().success());

    {
        let mut store = RedbKVStore::open(v.chain_file()).unwrap();
        let mut meta = read_recovery_metadata(&store).unwrap().unwrap();
        meta.schema_version = STORAGE_SCHEMA_VERSION - 1;
        write_recovery_metadata(&mut store, &meta).unwrap();
    }
    let genesis_file = v.devnet_dir().join("genesis.json");
    let mut genesis: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&genesis_file).unwrap()).unwrap();
    genesis["protocol"]["epoch_seconds"] = 7_200.into();
    std::fs::write(&genesis_file, genesis.to_string()).unwrap();

    let mut run = v.start(&["--shutdown-drain-ms", "0"]);
    let status = run.wait_exit(Duration::from_secs(20)).expect("refused");
    assert!(!status.success());
    let log = run.log_text();
    let found = format!(
        "schema version: found {}, expected {STORAGE_SCHEMA_VERSION}",
        STORAGE_SCHEMA_VERSION - 1
    );
    assert!(log.contains(&found), "{log}");
    assert!(log.contains("empty --data-dir"), "says what to do: {log}");
}
