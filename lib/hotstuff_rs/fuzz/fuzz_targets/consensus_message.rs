//! Borsh decoding of everything a peer sends (`networking::messages::Message`: votes,
//! certificates, proposals, timeout votes, block sync requests, responses with certificate
//! proofs, advertisements) and of stored blocks never panics.
#![no_main]

use borsh::BorshDeserialize;
use hotstuff_rs::networking::messages::Message;
use hotstuff_rs::types::block::{Block, BlockHeader};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = Message::try_from_slice(data);
    if let Ok(block) = Block::try_from_slice(data) {
        let _ = block.has_correct_hash();
    }
    if let Ok(header) = BlockHeader::try_from_slice(data) {
        let _ = header.has_correct_hash();
    }
});
