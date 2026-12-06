//! A transaction's canonical decoder never panics, and whatever it accepts re-encodes to the
//! same bytes: one transaction, one encoding, one digest (the signature cache and the block hash
//! depend on it).
#![no_main]

use libfuzzer_sys::fuzz_target;
use miraset_chain::core::types::Transaction;

fuzz_target!(|data: &[u8]| {
    if let Ok(tx) = Transaction::from_canonical_bytes(data) {
        assert_eq!(tx.to_canonical_bytes().as_deref(), Ok(data));
    }
});
