//! A compute receipt's canonical decoder never panics, and whatever it accepts re-encodes to
//! the same bytes (receipt digests and the verified-signature cache depend on it).
#![no_main]

use libfuzzer_sys::fuzz_target;
use miraset_chain::core::types::ComputeReceipt;

fuzz_target!(|data: &[u8]| {
    if let Ok(receipt) = ComputeReceipt::from_canonical_bytes(data) {
        assert_eq!(receipt.to_canonical_bytes().as_deref(), Ok(data));
    }
});
