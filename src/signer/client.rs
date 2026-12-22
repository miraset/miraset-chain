//! Remote signer client: a `hotstuff_rs` `ValidatorSigner` backed by the gRPC signer process
//! (key custody D3). The node holds no key.
//!
//! - At connect time the signer's public key and chain are fetched and checked against what the
//!   node expects (chain id, and optionally a pinned validator key).
//! - Every returned signature is verified against that public key over the exact signing bytes;
//!   a wrong-key or corrupted signature is a failure, never forwarded.
//! - Each request has a deadline. A request that misses it is sent again, unchanged, on a new
//!   connection, up to [`SIGN_ATTEMPTS`] times. A signer that is unreachable, reports a fault or
//!   never answers is a failure, which halts the node (fail closed).
//!
//! Asking again cannot produce a double signature. The signer may have handled the first request
//! after all, so its guard already holds the vote; the guard allows that same vote again and
//! refuses any other for the view (`Authorization::IdenticalResend`).
//!
//! `sign` blocks on an internal runtime, so it must be called from a plain thread (as the
//! `hotstuff_rs` threads are), not from inside an async runtime. `connect` likewise.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::crypto::{PqPublicKey, PqSignature};
use hotstuff_rs::types::crypto_primitives::verify_validator_signature;
use hotstuff_rs::types::data_types::SignatureBytes;
use hotstuff_rs::types::signer::{SignError, SignRequest, ValidatorSigner};
use hyper_util::rt::TokioIo;
use tokio::net::UnixStream;
use tokio::runtime::Runtime;
use tonic::transport::{Channel, Endpoint, Uri};

use super::convert::to_wire;
use super::proto;
use super::proto::validator_signer_client::ValidatorSignerClient;

/// Deadline for one signing round trip (local socket; views are ~1s).
pub const SIGN_TIMEOUT: Duration = Duration::from_secs(2);
/// How often one request is sent before the signer counts as failed. Together 10 s: the views
/// meanwhile are lost, but a disk that stalls for a few seconds does not take the validator down.
pub const SIGN_ATTEMPTS: u32 = 5;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// What the node expects of the signer it connects to.
#[derive(Clone, Debug)]
pub struct RemoteSignerExpectation {
    pub chain_id: u64,
    /// When set, the signer must serve exactly this hybrid validator key.
    pub validator: Option<PqPublicKey>,
}

struct Connection {
    /// Always `Some` until drop; taken there so it can be shut down without blocking.
    runtime: Option<Runtime>,
    client: ValidatorSignerClient<Channel>,
}

impl Drop for Connection {
    /// Dropping a `Runtime` blocks, which panics inside an async context. `start` may drop the
    /// client on its async runtime when a later startup step fails, and that panic would hide
    /// the startup error (TODO 8.5.3), so shut the runtime down without waiting.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

pub struct RemoteSigner {
    socket: PathBuf,
    public_key: PqPublicKey,
    connection: Mutex<Connection>,
}

impl RemoteSigner {
    /// Connect over the Unix socket at `socket` and check the signer's identity.
    pub fn connect(socket: &Path, expect: &RemoteSignerExpectation) -> Result<Self, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| format!("cannot start signer client runtime: {e}"))?;
        let mut client = runtime.block_on(open_channel(socket))?;
        let identity = runtime
            .block_on(async {
                let request = client.get_public_key(proto::GetPublicKeyRequest {});
                tokio::time::timeout(SIGN_TIMEOUT, request).await
            })
            .map_err(|_elapsed| "signer identity request timed out".to_string())?
            .map_err(|status| format!("signer identity request failed: {}", status.message()))?
            .into_inner();
        let public_key = check_identity(&identity, expect)?;
        Ok(Self {
            socket: socket.to_path_buf(),
            public_key,
            connection: Mutex::new(Connection {
                runtime: Some(runtime),
                client,
            }),
        })
    }

    fn call(&self, request: &SignRequest) -> Result<proto::SignResponse, SignError> {
        let mut connection = self
            .connection
            .lock()
            .map_err(|_| SignError::Failed("signer client lock poisoned".into()))?;
        let Connection { runtime, client } = &mut *connection;
        let runtime = runtime
            .as_ref()
            .ok_or_else(|| SignError::Failed("signer client runtime is shut down".into()))?;
        for attempt in 1..=SIGN_ATTEMPTS {
            let started = Instant::now();
            let answer = runtime.block_on(async {
                tokio::time::timeout(SIGN_TIMEOUT, client.sign(to_wire(request))).await
            });
            match answer {
                Ok(Ok(response)) => return Ok(response.into_inner()),
                Ok(Err(status)) => {
                    return Err(SignError::Failed(format!(
                        "remote signer at {}: {} ({:?})",
                        self.socket.display(),
                        status.message(),
                        status.code()
                    )));
                }
                Err(_elapsed) => {}
            }
            tracing::warn!(
                target: crate::observability::logging::SAFETY_LOG_TARGET,
                attempt,
                attempts = SIGN_ATTEMPTS,
                elapsed_ms = started.elapsed().as_millis() as u64,
                request = describe(request),
                "remote signer did not answer in time; asking again"
            );
            if attempt < SIGN_ATTEMPTS {
                // The old connection may be what is stuck. The answer is checked against the key
                // pinned at startup, so a new connection needs no new identity check.
                *client = runtime
                    .block_on(open_channel(&self.socket))
                    .map_err(SignError::Failed)?;
            }
        }
        Err(SignError::Failed(format!(
            "remote signer at {}: no answer to {SIGN_ATTEMPTS} requests of {SIGN_TIMEOUT:?} each",
            self.socket.display()
        )))
    }
}

/// The channel has no deadline of its own: tonic's `timeout` ends with the response headers, so an
/// answer that stalls after them would block for ever. Each call is timed as a whole instead.
async fn open_channel(socket: &Path) -> Result<ValidatorSignerClient<Channel>, String> {
    let path = socket.to_path_buf();
    let channel = Endpoint::from_static("http://signer.local")
        .connect_timeout(CONNECT_TIMEOUT)
        .connect_with_connector(tower::service_fn(move |_: Uri| {
            let path = path.clone();
            async move { Ok::<_, std::io::Error>(TokioIo::new(UnixStream::connect(path).await?)) }
        }))
        .await
        .map_err(|e| format!("cannot connect to signer at {}: {e}", socket.display()))?;
    Ok(ValidatorSignerClient::new(channel))
}

/// For the log: which message is waiting for its signature.
fn describe(request: &SignRequest) -> String {
    match request {
        SignRequest::PhaseVote { view, .. } => format!("phase vote, view {}", view.int()),
        SignRequest::TimeoutVote { view, .. } => format!("timeout vote, view {}", view.int()),
        SignRequest::AdvertiseBlock { .. } => "block advertisement".into(),
        SignRequest::TransportIdentity { .. } => "transport identity".into(),
    }
}

fn check_identity(
    identity: &proto::GetPublicKeyResponse,
    expect: &RemoteSignerExpectation,
) -> Result<PqPublicKey, String> {
    if identity.chain_id != expect.chain_id {
        return Err(format!(
            "signer is bound to chain {}, node runs chain {}",
            identity.chain_id, expect.chain_id
        ));
    }
    let key = PqPublicKey::from_bytes(&identity.public_key)
        .map_err(|e| format!("signer returned an invalid public key: {e}"))?;
    if let Some(pinned) = &expect.validator
        && *pinned != key
    {
        return Err(format!(
            "signer serves validator {}, expected {}",
            hex::encode(key.validator_id().to_bytes()),
            hex::encode(pinned.validator_id().to_bytes())
        ));
    }
    Ok(key)
}

/// Accept a returned signature only if it verifies for `request` under `public_key`.
pub fn verified_signature(
    public_key: &PqPublicKey,
    request: &SignRequest,
    raw: &[u8],
) -> Result<SignatureBytes, SignError> {
    let signature = PqSignature::from_bytes(raw)
        .map(SignatureBytes::new)
        .map_err(|_| SignError::Failed("signer returned a malformed signature".into()))?;
    if !verify_validator_signature(public_key, &request.signing_bytes(), &signature) {
        return Err(SignError::Failed(
            "signer returned a signature that does not verify".into(),
        ));
    }
    Ok(signature)
}

impl ValidatorSigner for RemoteSigner {
    fn public_key(&self) -> PqPublicKey {
        self.public_key.clone()
    }

    fn sign(&self, request: &SignRequest) -> Result<SignatureBytes, SignError> {
        match self.call(request)?.result {
            Some(proto::sign_response::Result::Signature(raw)) => {
                verified_signature(&self.public_key, request, &raw)
            }
            Some(proto::sign_response::Result::Refused(reason)) => Err(SignError::Refused(reason)),
            None => Err(SignError::Failed(
                "signer returned an empty response".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::PqSigningKey;
    use hotstuff_rs::types::crypto_primitives::validator_signing_message;
    use hotstuff_rs::types::data_types::{ChainID, ViewNumber};

    fn identity(chain_id: u64, key: &PqSigningKey) -> proto::GetPublicKeyResponse {
        proto::GetPublicKeyResponse {
            public_key: key.public_key().as_bytes().to_vec(),
            chain_id,
        }
    }

    #[test]
    fn test_identity_checks_chain_pin_and_key_shape() {
        let key = PqSigningKey::from_seed(&[5u8; 32]);
        let expect = RemoteSignerExpectation {
            chain_id: 7,
            validator: None,
        };
        assert!(check_identity(&identity(7, &key), &expect).is_ok());
        assert!(check_identity(&identity(8, &key), &expect).is_err());

        let pinned = RemoteSignerExpectation {
            chain_id: 7,
            validator: Some(PqSigningKey::from_seed(&[9u8; 32]).public_key().clone()),
        };
        assert!(check_identity(&identity(7, &key), &pinned).is_err());

        let malformed = proto::GetPublicKeyResponse {
            public_key: vec![1, 2, 3],
            chain_id: 7,
        };
        assert!(check_identity(&malformed, &expect).is_err());
    }

    #[test]
    fn test_only_signatures_that_verify_are_accepted() {
        let key = PqSigningKey::from_seed(&[5u8; 32]);
        let other = PqSigningKey::from_seed(&[6u8; 32]);
        let request = SignRequest::TimeoutVote {
            chain_id: ChainID::new(7),
            view: ViewNumber::new(3),
        };
        let message = validator_signing_message(&request.signing_bytes());
        let good = key.sign(&message).as_bytes().to_vec();
        let wrong_key = other.sign(&message).as_bytes().to_vec();
        // Signed without the validator domain: must not verify as a validator signature.
        let undomained = key.sign(&request.signing_bytes()).as_bytes().to_vec();
        let short = &good[..good.len() - 1];

        assert!(verified_signature(key.public_key(), &request, &good).is_ok());
        for bad in [&wrong_key[..], &undomained[..], short, &[0u8; 64][..]] {
            assert!(matches!(
                verified_signature(key.public_key(), &request, bad),
                Err(SignError::Failed(_))
            ));
        }
    }
}
