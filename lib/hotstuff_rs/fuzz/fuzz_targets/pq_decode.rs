//! Hybrid key and signature decoding: never panics, accepts only the canonical length and tag,
//! and a decoded value re-encodes (bytes and lowercase hex) to what was decoded.
#![no_main]

use hotstuff_rs::types::hybrid_signature::{
    PqPublicKey, PqSignature, PUBLIC_KEY_BYTES, SIGNATURE_BYTES,
};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(key) = PqPublicKey::from_bytes(data) {
        assert_eq!(data.len(), PUBLIC_KEY_BYTES);
        assert_eq!(key.as_bytes(), data);
        assert_eq!(PqPublicKey::from_hex(&key.to_hex()).as_ref(), Ok(&key));
        // One key, one address, one validator identity.
        assert_eq!(key.address().len(), 64);
        assert_eq!(key.validator_id().to_bytes(), key.ed25519_bytes());
    }
    if let Ok(signature) = PqSignature::from_bytes(data) {
        assert_eq!(data.len(), SIGNATURE_BYTES);
        assert_eq!(signature.as_bytes(), data);
        assert_eq!(PqSignature::from_hex(&signature.to_hex()), Ok(signature));
    }
    // The hex forms: arbitrary text never panics, and uppercase is refused.
    if let Ok(text) = std::str::from_utf8(data) {
        let _ = PqPublicKey::from_hex(text);
        let _ = PqSignature::from_hex(text);
        if text.bytes().any(|b| b.is_ascii_uppercase()) {
            assert!(PqPublicKey::from_hex(text).is_err());
            assert!(PqSignature::from_hex(text).is_err());
        }
    }
});
