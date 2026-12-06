//! Hybrid verification against one fixed key, message and valid signature. Any input that
//! differs from them must be refused: another message under the valid signature, another
//! signature over the message, or the valid signature under another key. A pass here is a
//! forgery (or a second encoding of one signature, which consensus must not accept either).
#![no_main]

use hotstuff_rs::types::hybrid_signature::{
    PqPublicKey, PqSignature, PqSigningKey, PUBLIC_KEY_BYTES, SIGNATURE_BYTES,
};
use libfuzzer_sys::fuzz_target;
use std::sync::OnceLock;

const MESSAGE: &[u8] = b"MIRASET fuzz message";

fn fixture() -> &'static (PqPublicKey, PqSignature) {
    static FIXTURE: OnceLock<(PqPublicKey, PqSignature)> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let signer = PqSigningKey::from_seed(&[3; 32]);
        let signature = signer.sign(MESSAGE);
        (signer.public_key().clone(), signature)
    })
}

fuzz_target!(|data: &[u8]| {
    let (key, valid) = fixture();
    assert_eq!(key.verify(data, valid).is_ok(), data == MESSAGE);
    if data.len() == SIGNATURE_BYTES && data != valid.as_bytes() {
        if let Ok(signature) = PqSignature::from_bytes(data) {
            assert!(key.verify(MESSAGE, &signature).is_err());
        }
    }
    if data.len() == PUBLIC_KEY_BYTES && data != key.as_bytes() {
        if let Ok(other) = PqPublicKey::from_bytes(data) {
            assert!(other.verify(MESSAGE, valid).is_err());
        }
    }
});
