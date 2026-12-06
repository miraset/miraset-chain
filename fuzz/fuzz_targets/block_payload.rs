//! A block's two data items, body and witness (post-quantum proposal §11). The input is split
//! into a body and a witness; the body's witness root is overwritten with the witness's root,
//! so the fuzzer reaches witness decoding instead of stopping at the hash check. Whatever
//! decodes must re-encode to the same body and witness, and the body alone must decode as a
//! detached payload that re-encodes to the same body.
#![no_main]

use libfuzzer_sys::fuzz_target;
use miraset_chain::core::types::BlockPayload;

/// Offset of the witness root in a body: magic (4), version (1), state root (32).
const WITNESS_ROOT_AT: usize = 4 + 1 + 32;

fuzz_target!(|data: &[u8]| {
    let Some((split, rest)) = data.split_first_chunk::<2>() else {
        return;
    };
    let split = usize::from(u16::from_be_bytes(*split)).min(rest.len());
    let (body, witness) = rest.split_at(split);
    let mut body = body.to_vec();
    if let Some(root) = body.get_mut(WITNESS_ROOT_AT..WITNESS_ROOT_AT + 32) {
        root.copy_from_slice(&BlockPayload::witness_root_of(witness));
    }

    if let Ok(detached) = BlockPayload::from_data_items(&body, None) {
        assert!(detached.is_witness_detached());
        assert_eq!(
            detached.to_canonical_bytes().as_deref(),
            Ok(body.as_slice())
        );
    }
    if let Ok(payload) = BlockPayload::from_data_items(&body, Some(witness)) {
        assert!(!payload.is_witness_detached());
        let (body_again, witness_again) = payload
            .to_body_and_witness()
            .expect("a decoded payload re-encodes");
        assert_eq!(body_again, body);
        assert_eq!(witness_again, witness);
    }
});
