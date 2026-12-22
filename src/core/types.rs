use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub use super::network::NetworkId;
use crate::crypto::{PqPublicKey, PqSignature, PqSigningKey};

/// Current canonical protocol encoding version (PRD R03). v2 (2026-12-05,
/// `docs/adr/proposal-post-quantum-signatures.md`): transaction public keys and signatures are
/// the hybrid Ed25519 + ML-DSA-65 scheme (`crate::crypto`) and are stored as raw bytes. v3
/// (2026-12-05): blocks store signatures apart from the body. v4 (2026-12-22): amounts are base
/// units of 10^-6 MIR; the layout is that of v3, but the same number means a millionth as much.
pub const PROTOCOL_ENCODING_VERSION: u8 = 4;

/// Domain-separation tags for cryptographic signing and commitments (PRD R03).
/// Transaction signatures. v3 (network-binding proposal, 2026-11-29) binds the network id in
/// place of v2's numeric chain id.
/// v4 (post-quantum proposal, 2026-12-05): signed by the hybrid scheme; `sender` is an address
/// (a hash of the public key), not the key.
pub const DOMAIN_TX_SIGN_V4: &[u8] = b"MIRASET:TX:SIGN:v4";
pub const DOMAIN_TX_COMMIT_V1: &[u8] = b"MIRASET:TX:COMMIT:v1";
/// Coordinator signatures over a receipt. The network id follows the domain, so a receipt
/// signed for one network never verifies on another that shares keys (since v3).
/// v4 (post-quantum proposal, 2026-12-05): hybrid signatures; the signed bytes also name the
/// coordinator address, which replaces the coordinator's public key in the receipt.
pub const DOMAIN_RECEIPT_SIGN_V4: &[u8] = b"MIRASET:RECEIPT:SIGN:v4";
/// Worker signatures sign the receipt under their own domain (the signer's role), so a
/// coordinator signature can never stand in for a worker's (or the reverse).
/// v4: the worker's hybrid signature, by the key registered for the worker's owner address.
pub const DOMAIN_RECEIPT_WORKER_SIGN_V4: &[u8] = b"MIRASET:RECEIPT:WORKER:v4";
pub const DOMAIN_RECEIPT_COMMIT_V1: &[u8] = b"MIRASET:RECEIPT:COMMIT:v1";
/// Domain of the SOW §6.3 receipt anchor: `receipt_hash = H(receipt_payload)`.
/// Signatures are not inside the preimage (they authorize it); the payload fields are.
pub const DOMAIN_RECEIPT_ANCHOR_V1: &[u8] = b"MIRASET:RECEIPT:ANCHOR:v1";
/// Domain of a receipt's entry in the per-node verified-signature cache
/// (`ComputeReceipt::verified_digest`). Never signed and never stored in a block.
pub const DOMAIN_RECEIPT_VERIFIED_V1: &[u8] = b"MIRASET:RECEIPT:VERIFIED:v1";
/// Domain of a transaction's verified-signature identity (`Transaction::verified_digest`):
/// node-local, never part of consensus.
pub const DOMAIN_TX_VERIFIED_V1: &[u8] = b"MIRASET:TX:VERIFIED:v1";
pub const DOMAIN_BLOCK_COMMIT_V1: &[u8] = b"MIRASET:BLOCK:COMMIT:v1";
/// Domain of a block's witness root: the hash of its signatures, which the block body commits
/// to so the signatures can be dropped later (owner decision 2026-12-05).
pub const DOMAIN_WITNESS_COMMIT_V1: &[u8] = b"MIRASET:WITNESS:COMMIT:v1";
pub const DOMAIN_STATE_COMMIT_V1: &[u8] = b"MIRASET:STATE:COMMIT:v1";

const TX_MAGIC: &[u8; 4] = b"MTX1";
const RECEIPT_MAGIC: &[u8; 4] = b"MRCP";
const BLOCK_MAGIC: &[u8; 4] = b"MBLK";
const WITNESS_MAGIC: &[u8; 4] = b"MWIT";

fn default_protocol_version() -> u8 {
    PROTOCOL_ENCODING_VERSION
}

/// Transaction representing a state transfer or interaction in MIRASET L1.
///
/// `sender` is the lowercase-hex Ed25519 public key that authorizes this transaction.
/// `verify_signature` rejects any transaction whose `sender` does not match `pubkey`,
/// so account identity is the signing key itself; there is no separate address registry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transaction {
    #[serde(default = "default_protocol_version")]
    pub version: u8,
    pub sender: String,
    pub nonce: u64,
    pub recipient: String,
    pub amount: u64,
    pub fee: u64,
    pub payload: Vec<u8>,
    /// The sender's hybrid public key (lowercase hex, `crate::crypto`), or empty. When set, its
    /// address must equal `sender`; the first applied transaction that carries it registers it.
    /// Empty: the signature is checked against the sender's registered key.
    #[serde(default)]
    pub pubkey: String,
    /// Hybrid Ed25519 + ML-DSA-65 signature (lowercase hex) over `canonical_sign_bytes()`.
    #[serde(default)]
    pub signature: String,
}

/// Appends a length-prefixed byte string, so adjacent variable-length fields in a
/// canonical signing payload cannot be shifted into one another (e.g. recipient
/// bytes bleeding into the following payload bytes).
/// Bytes of the `u32` length prefix in front of each variable-length canonical field.
const LENGTH_PREFIX_BYTES: usize = 4;
/// Items a payload decoder reserves room for up front; more grow the vector as they are read.
const PREALLOCATED_ITEMS: usize = 1024;

fn write_length_prefixed(buf: &mut Vec<u8>, bytes: &[u8]) {
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
}

fn read_u8(input: &mut &[u8]) -> Result<u8, &'static str> {
    if input.is_empty() {
        return Err("unexpected end of canonical input (u8)");
    }
    let v = input[0];
    *input = &input[1..];
    Ok(v)
}

fn read_u32(input: &mut &[u8]) -> Result<u32, &'static str> {
    if input.len() < 4 {
        return Err("unexpected end of canonical input (u32)");
    }
    let mut arr = [0u8; 4];
    arr.copy_from_slice(&input[..4]);
    *input = &input[4..];
    Ok(u32::from_be_bytes(arr))
}

fn read_u64(input: &mut &[u8]) -> Result<u64, &'static str> {
    if input.len() < 8 {
        return Err("unexpected end of canonical input (u64)");
    }
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&input[..8]);
    *input = &input[8..];
    Ok(u64::from_be_bytes(arr))
}

fn read_length_prefixed_bytes(input: &mut &[u8]) -> Result<Vec<u8>, &'static str> {
    let len = read_u32(input)? as usize;
    if input.len() < len {
        return Err("unexpected end of canonical input (length-prefixed bytes)");
    }
    let out = input[..len].to_vec();
    *input = &input[len..];
    Ok(out)
}

fn read_length_prefixed_string(input: &mut &[u8]) -> Result<String, &'static str> {
    let bytes = read_length_prefixed_bytes(input)?;
    String::from_utf8(bytes).map_err(|_| "invalid UTF-8 in canonical string field")
}

/// Computes a deterministic domain-separated state commitment root over key-value entries.
pub fn compute_state_commitment(entries: &[(&[u8], &[u8])]) -> [u8; 32] {
    let mut sorted: Vec<(&[u8], &[u8])> = entries.to_vec();
    sorted.sort_by(|(ka, va), (kb, vb)| ka.cmp(kb).then_with(|| va.cmp(vb)));

    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_STATE_COMMIT_V1);
    hasher.update([PROTOCOL_ENCODING_VERSION]);
    hasher.update((sorted.len() as u32).to_be_bytes());
    for (k, v) in sorted {
        hasher.update((k.len() as u32).to_be_bytes());
        hasher.update(k);
        hasher.update((v.len() as u32).to_be_bytes());
        hasher.update(v);
    }
    hasher.finalize().into()
}

/// Base units per MIR (owner decision 2026-12-22: 6 decimal places). All chain amounts —
/// balances, escrows, prices, rewards, bonds and fees — are integer base units, so reward shares
/// down to 10^-6 MIR are representable and small shares no longer round to zero.
pub const MIR: u64 = 1_000_000;

/// Minimum worker bond required to register and serve tasks (ADR-0007 / protocol/model.md: 100 MIR).
pub const MIN_WORKER_BOND: u64 = 100 * MIR;

/// Base slashing penalty for worker receipt or delivery fraud (ADR-0007: 10% base).
pub const WORKER_BASE_SLASH_BPS: u64 = 1000; // 10.00%

/// Normative slash of the slashable bond (`stake + unbonding`), in basis points.
///
/// The applied rate is `min(WORKER_BASE_SLASH_BPS, max_slash_bps)`: governance may cap the
/// penalty below the 10% base (SOW §5.3) and may not raise it by supplying an amount.
/// `None` when the bond is zero or the rate rounds to zero.
pub fn worker_slash_amount(stake: u64, unbonding: u64, max_slash_bps: u64) -> Option<u64> {
    if max_slash_bps == 0 || max_slash_bps > 10_000 {
        return None;
    }
    let bps = WORKER_BASE_SLASH_BPS.min(max_slash_bps);
    let bond = stake.checked_add(unbonding)?;
    if bond == 0 {
        return None;
    }
    let amount = u64::try_from((bond as u128).checked_mul(bps as u128)? / 10_000).ok()?;
    (amount > 0).then_some(amount)
}

/// Whether submit and challenge are successive phases of one epoch (SOW §8.1).
///
/// When `submit + challenge` fits in `epoch_seconds`, receipts close at the end of the submit
/// window and challenges run until `submit + challenge`. Shorter test epochs keep a per-receipt
/// challenge deadline so a receipt can still be disputed before it is finalized.
pub fn settlement_windows_are_global(params: &ProtocolParams) -> bool {
    params
        .submit_window_seconds
        .saturating_add(params.challenge_window_seconds)
        <= params.epoch_seconds
}

/// Receipts are accepted while the epoch's submit window is open (SOW §8.1).
pub fn submit_window_open(params: &ProtocolParams, epoch_start: u64, now_secs: u64) -> bool {
    now_secs < epoch_start.saturating_add(params.submit_window_seconds)
}

/// A submitted receipt can be challenged at `now_secs` (SOW §8.1, §8.3).
pub fn challenge_window_open(
    params: &ProtocolParams,
    epoch_start: u64,
    submitted_at: u64,
    now_secs: u64,
) -> bool {
    if now_secs < submitted_at {
        return false;
    }
    if settlement_windows_are_global(params) {
        let open = epoch_start.saturating_add(params.submit_window_seconds);
        let close = open.saturating_add(params.challenge_window_seconds);
        now_secs >= open && now_secs < close
    } else {
        now_secs < submitted_at.saturating_add(params.challenge_window_seconds)
    }
}

/// Earliest unix second at which a receipt submitted at `submitted_at` may be finalized.
pub fn receipt_finalize_deadline(
    params: &ProtocolParams,
    epoch_start: u64,
    submitted_at: u64,
) -> u64 {
    if settlement_windows_are_global(params) {
        epoch_start
            .saturating_add(params.submit_window_seconds)
            .saturating_add(params.challenge_window_seconds)
    } else {
        submitted_at.saturating_add(params.challenge_window_seconds)
    }
}

/// SHA-256 hex of the SOW §6.3 receipt payload (epoch, time, and the job/response hashes).
#[allow(clippy::too_many_arguments)]
pub fn receipt_anchor_hex(
    job_id: &str,
    epoch_id: u64,
    worker_pubkey: &str,
    model_id: &str,
    request_hash: &str,
    response_stream_hash: &str,
    output_tokens: u64,
    price_per_token: u64,
    timestamp_start: u64,
    timestamp_end: u64,
) -> String {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(DOMAIN_RECEIPT_ANCHOR_V1);
    write_length_prefixed(&mut bytes, job_id.as_bytes());
    bytes.extend_from_slice(&epoch_id.to_be_bytes());
    write_length_prefixed(&mut bytes, worker_pubkey.as_bytes());
    write_length_prefixed(&mut bytes, model_id.as_bytes());
    write_length_prefixed(&mut bytes, request_hash.as_bytes());
    write_length_prefixed(&mut bytes, response_stream_hash.as_bytes());
    bytes.extend_from_slice(&output_tokens.to_be_bytes());
    bytes.extend_from_slice(&price_per_token.to_be_bytes());
    bytes.extend_from_slice(&timestamp_start.to_be_bytes());
    bytes.extend_from_slice(&timestamp_end.to_be_bytes());
    let mut hasher = Sha256::new();
    hasher.update(&bytes);
    hex::encode(hasher.finalize())
}

/// Actions that a worker or governance/coordinator can execute for worker stake bonds (ADR-0007).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkerBondAction {
    /// Register or increase a worker's stake bond.
    Register {
        worker_id: String,
        bond_amount: u64,
        vram_gib: u64,
        endpoint: String,
    },
    /// Unbond stake (returns unbonded amount to worker owner account).
    Unbond { worker_id: String, amount: u64 },
    /// Slash worker bond due to verified fault or challenge (ADR-0007).
    ///
    /// `slash_amount` is not the penalty. Execution burns the normative 10% base, capped by
    /// `ProtocolParams::max_slash_bps`. A non-zero `slash_amount` that is not that penalty is
    /// rejected. Zero means "apply the normative penalty".
    Slash {
        worker_id: String,
        slash_amount: u64,
        reason: String,
    },
    /// Signed epoch capacity snapshot (SOW §6.1 / §7 `ResourceSnapshot`).
    ///
    /// Uptime and available VRAM for `epoch_id`. Registration VRAM is not a measurement:
    /// only this snapshot scores the capacity pool (REWARDS §3, §5.2).
    ReportCapacity {
        worker_id: String,
        epoch_id: u64,
        uptime_bps: u64,
        vram_gib: u64,
    },
}

impl WorkerBondAction {
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

impl Transaction {
    pub fn new(
        sender: impl Into<String>,
        nonce: u64,
        recipient: impl Into<String>,
        amount: u64,
        fee: u64,
    ) -> Self {
        Self {
            version: PROTOCOL_ENCODING_VERSION,
            sender: sender.into(),
            nonce,
            recipient: recipient.into(),
            amount,
            fee,
            payload: Vec::new(),
            pubkey: String::new(),
            signature: String::new(),
        }
    }

    /// Construct a worker bond transaction (register, unbond, or slash).
    pub fn new_worker_bond(
        sender: impl Into<String>,
        nonce: u64,
        fee: u64,
        action: WorkerBondAction,
    ) -> Result<Self, serde_json::Error> {
        let payload = action.to_bytes()?;
        let amount = match &action {
            WorkerBondAction::Register { bond_amount, .. } => *bond_amount,
            _ => 0,
        };
        Ok(Self {
            version: PROTOCOL_ENCODING_VERSION,
            sender: sender.into(),
            nonce,
            recipient: "system:worker_registry".to_string(),
            amount,
            fee,
            payload,
            pubkey: String::new(),
            signature: String::new(),
        })
    }

    /// Construct a transaction that triggers epoch finalization and rollover.
    pub fn new_epoch_advance(
        sender: impl Into<String>,
        nonce: u64,
        fee: u64,
        epoch_id: u64,
    ) -> Self {
        Self {
            version: PROTOCOL_ENCODING_VERSION,
            sender: sender.into(),
            nonce,
            recipient: "system:epoch_manager".to_string(),
            amount: 0,
            fee,
            payload: epoch_id.to_be_bytes().to_vec(),
            pubkey: String::new(),
            signature: String::new(),
        }
    }

    /// Canonical message bytes for cryptographic signature verification: domain, then the
    /// network id, so a transaction signed for one network never verifies on another that
    /// shares keys, state and nonces (TX:SIGN:v4).
    pub fn canonical_sign_bytes(&self, network: NetworkId) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(DOMAIN_TX_SIGN_V4);
        bytes.extend_from_slice(network.as_bytes());
        bytes.push(self.version);
        write_length_prefixed(&mut bytes, self.sender.as_bytes());
        bytes.extend_from_slice(&self.nonce.to_be_bytes());
        write_length_prefixed(&mut bytes, self.recipient.as_bytes());
        bytes.extend_from_slice(&self.amount.to_be_bytes());
        bytes.extend_from_slice(&self.fee.to_be_bytes());
        write_length_prefixed(&mut bytes, &self.payload);
        // The carried key (or its absence) is signed too, so a relay cannot add or strip it
        // and give one signed transaction two digests.
        write_length_prefixed(&mut bytes, self.pubkey.as_bytes());
        bytes
    }

    /// Serialize transaction into versioned canonical binary format.
    pub fn to_canonical_bytes(&self) -> Result<Vec<u8>, &'static str> {
        self.encode(true)
    }

    /// The canonical encoding with an empty signature: how a block body carries it, the
    /// signature going to the block's witness (`BlockPayload`).
    fn to_body_bytes(&self) -> Result<Vec<u8>, &'static str> {
        self.encode(false)
    }

    fn encode(&self, with_signature: bool) -> Result<Vec<u8>, &'static str> {
        if self.version != PROTOCOL_ENCODING_VERSION {
            return Err("unsupported transaction encoding version");
        }
        let mut buf = Vec::new();
        buf.extend_from_slice(TX_MAGIC);
        buf.push(self.version);
        write_length_prefixed(&mut buf, self.sender.as_bytes());
        buf.extend_from_slice(&self.nonce.to_be_bytes());
        write_length_prefixed(&mut buf, self.recipient.as_bytes());
        buf.extend_from_slice(&self.amount.to_be_bytes());
        buf.extend_from_slice(&self.fee.to_be_bytes());
        write_length_prefixed(&mut buf, &self.payload);
        write_length_prefixed(
            &mut buf,
            &decode_hex_field(&self.pubkey, "invalid hex in pubkey")?,
        );
        let signature = if with_signature {
            decode_hex_field(&self.signature, "invalid hex in signature")?
        } else {
            Vec::new()
        };
        write_length_prefixed(&mut buf, &signature);
        Ok(buf)
    }

    /// Deserialize transaction from versioned canonical binary format, rejecting
    /// unsupported versions, malformed lengths, or trailing bytes.
    pub fn from_canonical_bytes(mut input: &[u8]) -> Result<Self, &'static str> {
        if input.len() < 4 || &input[..4] != TX_MAGIC {
            return Err("invalid transaction canonical magic");
        }
        input = &input[4..];
        let version = read_u8(&mut input)?;
        if version != PROTOCOL_ENCODING_VERSION {
            return Err("unsupported transaction encoding version");
        }
        let sender = read_length_prefixed_string(&mut input)?;
        let nonce = read_u64(&mut input)?;
        let recipient = read_length_prefixed_string(&mut input)?;
        let amount = read_u64(&mut input)?;
        let fee = read_u64(&mut input)?;
        let payload = read_length_prefixed_bytes(&mut input)?;
        let pubkey = hex::encode(read_length_prefixed_bytes(&mut input)?);
        let signature = hex::encode(read_length_prefixed_bytes(&mut input)?);
        if !input.is_empty() {
            return Err("noncanonical trailing bytes in transaction");
        }
        Ok(Self {
            version,
            sender,
            nonce,
            recipient,
            amount,
            fee,
            payload,
            pubkey,
            signature,
        })
    }

    /// Size of this transaction's canonical encoding, signature and any key included: the
    /// size the protocol minimum fee is charged for (`ProtocolParams::min_fee`). `None` when it
    /// has no canonical encoding.
    #[must_use]
    pub fn encoded_len(&self) -> Option<usize> {
        self.to_canonical_bytes().ok().map(|bytes| bytes.len())
    }

    /// Whether this transaction pays at least the protocol minimum fee for its size.
    #[must_use]
    pub fn pays_protocol_fee(&self, params: &ProtocolParams) -> bool {
        if params.fee_base == 0 && params.fee_per_byte == 0 {
            // Unpriced: no need to encode (a transaction without a canonical encoding fails
            // its signature check anyway).
            return true;
        }
        self.encoded_len()
            .and_then(|len| params.min_fee(len))
            .is_some_and(|min| self.fee >= min)
    }

    /// Domain-separated cryptographic commitment hash for this transaction.
    pub fn commitment_hash(&self) -> Result<[u8; 32], &'static str> {
        let canonical = self.to_canonical_bytes()?;
        let mut hasher = Sha256::new();
        hasher.update(DOMAIN_TX_COMMIT_V1);
        hasher.update(&canonical);
        Ok(hasher.finalize().into())
    }

    /// Sign this transaction with `signing_key` for network `network`. Sets `sender` to the key's
    /// address. With `include_pubkey` the transaction carries the full public key, which
    /// registers it on chain; an account's first transaction must carry it, later ones may
    /// leave it out (`docs/adr/proposal-post-quantum-signatures.md` P2).
    pub fn sign_with(
        &mut self,
        signing_key: &PqSigningKey,
        network: NetworkId,
        include_pubkey: bool,
    ) {
        self.sender = signing_key.address();
        self.pubkey = if include_pubkey {
            signing_key.public_key().to_hex()
        } else {
            String::new()
        };
        let sign_bytes = self.canonical_sign_bytes(network);
        self.signature = signing_key.sign(&sign_bytes).to_hex();
    }

    /// SHA-256 of the network id and this transaction's canonical bytes, signature included:
    /// its identity for the per-node verified-signature cache (`mempool::SignatureCache`). The
    /// network id is in the digest so that a cache entry can only ever mean "verified for this
    /// network", even if one cache were shared between networks. `None` when it has no
    /// canonical encoding (an unsupported version, which also fails `verify_signature`).
    pub fn canonical_digest(&self, network: NetworkId) -> Option<[u8; 32]> {
        self.to_canonical_bytes().ok().map(|bytes| {
            let mut hasher = Sha256::new();
            hasher.update(network.as_bytes());
            hasher.update(&bytes);
            hasher.finalize().into()
        })
    }

    /// Identity of this transaction's verified signature for the per-node cache
    /// (`mempool::SignatureCache`): its [`Self::canonical_digest`] bound to the key that
    /// authorizes it, `registered` if the sender has one, else the carried key. A rotation
    /// (vault ADR-0021) changes the registered key, so a signature verified against the old key
    /// is never a hit under the new one. A carried key and the same key once registered give the
    /// same identity. `None` without a canonical encoding or any key: never cached.
    pub fn verified_digest(
        &self,
        network: NetworkId,
        registered: Option<&PqPublicKey>,
    ) -> Option<[u8; 32]> {
        let digest = self.canonical_digest(network)?;
        let mut hasher = Sha256::new();
        hasher.update(DOMAIN_TX_VERIFIED_V1);
        hasher.update(digest);
        match registered {
            Some(key) => hasher.update(key.as_bytes()),
            None if self.pubkey.is_empty() => return None,
            None => hasher.update(hex::decode(&self.pubkey).ok()?),
        }
        Some(hasher.finalize().into())
    }

    /// The key that authorizes this transaction (see [`signer_key`]): `registered`, the key
    /// the chain holds for `sender`, if any, else the carried key, which must hash to `sender`.
    /// Callers pass the registered key whenever there is one.
    pub fn signer_key(
        &self,
        registered: Option<&PqPublicKey>,
    ) -> Result<PqPublicKey, &'static str> {
        signer_key(&self.sender, &self.pubkey, registered)
    }

    /// Verify the sender's signature. Unlike `ComputeReceipt::verify_signature`, a missing
    /// signature is always rejected: transactions move funds and must always be authenticated.
    /// `network` is the network the verifier runs; `registered` is the key the chain holds for
    /// `sender`, if any (see [`Self::signer_key`]).
    pub fn verify_signature(
        &self,
        network: NetworkId,
        registered: Option<&PqPublicKey>,
    ) -> Result<(), &'static str> {
        if self.version != PROTOCOL_ENCODING_VERSION {
            return Err("unsupported transaction encoding version");
        }
        if self.signature.is_empty() {
            return Err("missing transaction signature");
        }
        let key = self.signer_key(registered)?;
        let signature =
            PqSignature::from_hex(&self.signature).map_err(|_| "invalid transaction signature")?;
        key.verify(&self.canonical_sign_bytes(network), &signature)
            .map_err(|_| "transaction signature verification failed")
    }
}

/// The key that authorizes a signer named by `address` (vault ADR-0021):
/// - if a key is `registered` for the address, it is the only one; a `carried` key (hex) must
///   be that key. A rotation may have registered a key that no longer hashes to the address,
///   and the original key, which still does, then authorizes nothing;
/// - otherwise the `carried` key, which must hash to `address` (first use).
pub fn signer_key(
    address: &str,
    carried: &str,
    registered: Option<&PqPublicKey>,
) -> Result<PqPublicKey, &'static str> {
    if let Some(key) = registered {
        if !carried.is_empty() && carried != key.to_hex() {
            return Err("carried public key is not the sender's registered key");
        }
        return Ok(key.clone());
    }
    if carried.is_empty() {
        return Err("signer has no registered public key; include pubkey");
    }
    let key = PqPublicKey::from_hex(carried).map_err(|_| "invalid public key")?;
    if key.address() != address {
        return Err("signer address is not the address of its public key");
    }
    Ok(key)
}

/// Hex-decode a key or signature field for the canonical encoding; an empty field stays empty.
/// Lowercase only: one encoding per value, as verification accepts (`crate::crypto`), so a
/// cached digest never stands for a spelling that would not verify.
fn decode_hex_field(field: &str, error: &'static str) -> Result<Vec<u8>, &'static str> {
    if field.bytes().any(|b| b.is_ascii_uppercase()) {
        return Err(error);
    }
    hex::decode(field).map_err(|_| error)
}

/// Compute receipt for MIRASET Proof of Compute & Capacity (PoCC): one settled job (TODO 8.5.1).
///
/// PoCC is Proof of Compute **& Capacity** (SOW §6), an accounting of useful work and available
/// capacity. A receipt does **not** prove that inference was correct or that a customer paid off
/// chain: `proof_hash` is an opaque commitment the coordinator and worker sign (SOW §6.3 receipt
/// anchor, for audit and disputes), and the chain never checks it against model output.
///
/// The chain settles a receipt only if (REWARDS.md §3.3, §6; ADR-0007, ADR-0009):
/// - it is co-signed by a coordinator key listed in genesis (`ProtocolParams::coordinators`);
/// - it is signed by the worker's registered key (the worker's `owner_address`), and the worker
///   is registered with at least `MIN_WORKER_BOND`;
/// - the task was not settled before;
/// - it names a client account that confirmed delivery, and
///   `client_cost == worker_reward == tokens_computed × price_per_token`;
/// - `proof_hash` is the SOW §6.3 anchor over the job, epoch, timestamps, and request/response
///   hashes (`receipt_anchor_hex`);
/// - a prepaid job escrow covers the cost (REWARDS §6).
///
/// Inclusion anchors the receipt and reserves escrow. Payment waits for the challenge window
/// and epoch finalization (SOW §8): unchallenged jobs pay the worker from escrow and refund
/// the unused prepay; a proven challenge refunds the escrow and slashes the bond.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComputeReceipt {
    #[serde(default = "default_protocol_version")]
    pub version: u8,
    pub task_id: String,
    pub worker_id: String,
    pub model_hash: String,
    pub proof_hash: String,
    #[serde(default)]
    pub gas_reward: u64,
    /// Client account debited for compute usage.
    #[serde(default)]
    pub client_address: String,
    /// Permissioned Coordinator ID that co-signs the work receipt.
    #[serde(default)]
    pub coordinator_id: String,
    /// Total inference tokens generated and delivered.
    #[serde(default)]
    pub tokens_computed: u64,
    /// Amount debited from the client's balance/escrow.
    #[serde(default)]
    pub client_cost: u64,
    /// Net reward credited to the worker (defaults to gas_reward if 0).
    #[serde(default)]
    pub worker_reward: u64,
    /// Indicates that the client received all generated tokens/output.
    #[serde(default)]
    pub client_confirmed: bool,
    /// Coordinator signature (hex, hybrid Ed25519 + ML-DSA-65; `crate::crypto`).
    #[serde(default)]
    pub signature: String,
    /// Address of the coordinator; its public key must be listed in genesis (`ProtocolParams`).
    #[serde(default)]
    pub coordinator: String,
    /// Worker's Ed25519 signature (hex) over the same signing bytes, by the key registered as
    /// the worker's owner.
    #[serde(default)]
    pub worker_signature: String,
    /// Accounting epoch this job belongs to (SOW §6.3 `epoch_id`).
    #[serde(default)]
    pub epoch_id: u64,
    /// Worker owner public key, hex (SOW §6.3 `worker_pubkey`). Must be the registered key.
    #[serde(default)]
    pub worker_pubkey: String,
    /// Hash of the prompt and parameters; the prompt stays off-chain (SOW §6.3).
    #[serde(default)]
    pub request_hash: String,
    /// Hash of the streamed output or the final output (SOW §6.3 `response_stream_hash`).
    #[serde(default)]
    pub response_stream_hash: String,
    /// Token price copied into the anchor; must equal the genesis parameter.
    #[serde(default)]
    pub price_per_token: u64,
    /// Job start, unix seconds (SOW §6.3 `timestamp_start`).
    #[serde(default)]
    pub timestamp_start: u64,
    /// Job end, unix seconds (SOW §6.3 `timestamp_end`).
    #[serde(default)]
    pub timestamp_end: u64,
}

fn write_anchor_fields(receipt: &ComputeReceipt, buf: &mut Vec<u8>) {
    buf.extend_from_slice(&receipt.epoch_id.to_be_bytes());
    write_length_prefixed(buf, receipt.worker_pubkey.as_bytes());
    write_length_prefixed(buf, receipt.request_hash.as_bytes());
    write_length_prefixed(buf, receipt.response_stream_hash.as_bytes());
    buf.extend_from_slice(&receipt.price_per_token.to_be_bytes());
    buf.extend_from_slice(&receipt.timestamp_start.to_be_bytes());
    buf.extend_from_slice(&receipt.timestamp_end.to_be_bytes());
}

impl ComputeReceipt {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        task_id: impl Into<String>,
        client_address: impl Into<String>,
        worker_id: impl Into<String>,
        coordinator_id: impl Into<String>,
        model_hash: impl Into<String>,
        proof_hash: impl Into<String>,
        tokens_computed: u64,
        client_cost: u64,
        worker_reward: u64,
    ) -> Self {
        Self {
            version: PROTOCOL_ENCODING_VERSION,
            task_id: task_id.into(),
            worker_id: worker_id.into(),
            model_hash: model_hash.into(),
            proof_hash: proof_hash.into(),
            gas_reward: worker_reward,
            client_address: client_address.into(),
            coordinator_id: coordinator_id.into(),
            tokens_computed,
            client_cost,
            worker_reward,
            client_confirmed: true,
            signature: String::new(),
            coordinator: String::new(),
            worker_signature: String::new(),
            epoch_id: 0,
            worker_pubkey: String::new(),
            request_hash: String::new(),
            response_stream_hash: String::new(),
            price_per_token: 0,
            timestamp_start: 0,
            timestamp_end: 0,
        }
    }

    /// SOW §6.3 anchor of this receipt's job, epoch, time, and hash fields.
    pub fn anchor_hex(&self) -> String {
        receipt_anchor_hex(
            &self.task_id,
            self.epoch_id,
            &self.worker_pubkey,
            &self.model_hash,
            &self.request_hash,
            &self.response_stream_hash,
            self.tokens_computed,
            self.price_per_token,
            self.timestamp_start,
            self.timestamp_end,
        )
    }

    /// Set `proof_hash` to [`Self::anchor_hex`]. Call before signing.
    pub fn seal_anchor(&mut self) {
        self.proof_hash = self.anchor_hex();
    }

    /// Bytes the coordinator signs for network `network`: domain, network id, then the receipt's
    /// fields (length-prefixed).
    pub fn canonical_sign_bytes(&self, network: NetworkId) -> Vec<u8> {
        self.sign_bytes_under(DOMAIN_RECEIPT_SIGN_V4, network)
    }

    /// `domain ‖ network_id (32) ‖ version ‖ fields`: the role is the domain.
    fn sign_bytes_under(&self, domain: &[u8], network: NetworkId) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(domain);
        bytes.extend_from_slice(network.as_bytes());
        bytes.push(self.version);
        write_length_prefixed(&mut bytes, self.task_id.as_bytes());
        write_length_prefixed(&mut bytes, self.client_address.as_bytes());
        write_length_prefixed(&mut bytes, self.worker_id.as_bytes());
        write_length_prefixed(&mut bytes, self.coordinator_id.as_bytes());
        write_length_prefixed(&mut bytes, self.coordinator.as_bytes());
        write_length_prefixed(&mut bytes, self.model_hash.as_bytes());
        write_length_prefixed(&mut bytes, self.proof_hash.as_bytes());
        bytes.extend_from_slice(&self.tokens_computed.to_be_bytes());
        bytes.extend_from_slice(&self.client_cost.to_be_bytes());
        bytes.extend_from_slice(&self.worker_reward.to_be_bytes());
        bytes.push(u8::from(self.client_confirmed));
        write_anchor_fields(self, &mut bytes);
        bytes
    }

    /// Serialize compute receipt into versioned canonical binary format.
    pub fn to_canonical_bytes(&self) -> Result<Vec<u8>, &'static str> {
        self.encode(true)
    }

    /// The canonical encoding with both signatures empty, as a block body carries it.
    fn to_body_bytes(&self) -> Result<Vec<u8>, &'static str> {
        self.encode(false)
    }

    fn encode(&self, with_signatures: bool) -> Result<Vec<u8>, &'static str> {
        if self.version != PROTOCOL_ENCODING_VERSION {
            return Err("unsupported receipt encoding version");
        }
        let mut buf = Vec::new();
        buf.extend_from_slice(RECEIPT_MAGIC);
        buf.push(self.version);
        write_length_prefixed(&mut buf, self.task_id.as_bytes());
        write_length_prefixed(&mut buf, self.worker_id.as_bytes());
        write_length_prefixed(&mut buf, self.model_hash.as_bytes());
        write_length_prefixed(&mut buf, self.proof_hash.as_bytes());
        buf.extend_from_slice(&self.gas_reward.to_be_bytes());
        write_length_prefixed(&mut buf, self.client_address.as_bytes());
        write_length_prefixed(&mut buf, self.coordinator_id.as_bytes());
        buf.extend_from_slice(&self.tokens_computed.to_be_bytes());
        buf.extend_from_slice(&self.client_cost.to_be_bytes());
        buf.extend_from_slice(&self.worker_reward.to_be_bytes());
        buf.push(u8::from(self.client_confirmed));
        write_anchor_fields(self, &mut buf);
        let (signature, worker_signature) = if with_signatures {
            (
                decode_hex_field(&self.signature, "invalid hex in signature")?,
                decode_hex_field(&self.worker_signature, "invalid hex in worker signature")?,
            )
        } else {
            (Vec::new(), Vec::new())
        };
        write_length_prefixed(&mut buf, &signature);
        write_length_prefixed(&mut buf, self.coordinator.as_bytes());
        write_length_prefixed(&mut buf, &worker_signature);
        Ok(buf)
    }

    /// Deserialize compute receipt from versioned canonical binary format, rejecting
    /// unsupported versions, invalid boolean flags, or trailing bytes.
    pub fn from_canonical_bytes(mut input: &[u8]) -> Result<Self, &'static str> {
        if input.len() < 4 || &input[..4] != RECEIPT_MAGIC {
            return Err("invalid receipt canonical magic");
        }
        input = &input[4..];
        let version = read_u8(&mut input)?;
        if version != PROTOCOL_ENCODING_VERSION {
            return Err("unsupported receipt encoding version");
        }
        let task_id = read_length_prefixed_string(&mut input)?;
        let worker_id = read_length_prefixed_string(&mut input)?;
        let model_hash = read_length_prefixed_string(&mut input)?;
        let proof_hash = read_length_prefixed_string(&mut input)?;
        let gas_reward = read_u64(&mut input)?;
        let client_address = read_length_prefixed_string(&mut input)?;
        let coordinator_id = read_length_prefixed_string(&mut input)?;
        let tokens_computed = read_u64(&mut input)?;
        let client_cost = read_u64(&mut input)?;
        let worker_reward = read_u64(&mut input)?;
        let confirmed_byte = read_u8(&mut input)?;
        let client_confirmed = match confirmed_byte {
            0 => false,
            1 => true,
            _ => return Err("noncanonical boolean value in receipt"),
        };
        let epoch_id = read_u64(&mut input)?;
        let worker_pubkey = read_length_prefixed_string(&mut input)?;
        let request_hash = read_length_prefixed_string(&mut input)?;
        let response_stream_hash = read_length_prefixed_string(&mut input)?;
        let price_per_token = read_u64(&mut input)?;
        let timestamp_start = read_u64(&mut input)?;
        let timestamp_end = read_u64(&mut input)?;
        let signature = hex::encode(read_length_prefixed_bytes(&mut input)?);
        let coordinator = read_length_prefixed_string(&mut input)?;
        let worker_signature = hex::encode(read_length_prefixed_bytes(&mut input)?);
        if !input.is_empty() {
            return Err("noncanonical trailing bytes in receipt");
        }
        Ok(Self {
            version,
            task_id,
            worker_id,
            model_hash,
            proof_hash,
            gas_reward,
            client_address,
            coordinator_id,
            tokens_computed,
            client_cost,
            worker_reward,
            client_confirmed,
            signature,
            coordinator,
            worker_signature,
            epoch_id,
            worker_pubkey,
            request_hash,
            response_stream_hash,
            price_per_token,
            timestamp_start,
            timestamp_end,
        })
    }

    /// Identity of this receipt's two signatures for the per-node verified-signature cache
    /// (`mempool::SignatureCache::verify_receipt`): SHA-256 of a domain, the network id, the
    /// coordinator and worker keys they were checked against, and the canonical bytes with both
    /// signatures. Every input the two checks read is in it, so a cache hit can only stand for a
    /// check that would pass. `None` without a canonical encoding (an unsupported version,
    /// which also fails `verify_signature`).
    pub fn verified_digest(
        &self,
        network: NetworkId,
        coordinator_key: &PqPublicKey,
        worker_key: &PqPublicKey,
    ) -> Option<[u8; 32]> {
        self.to_canonical_bytes().ok().map(|bytes| {
            let mut hasher = Sha256::new();
            hasher.update(DOMAIN_RECEIPT_VERIFIED_V1);
            hasher.update(network.as_bytes());
            hasher.update(coordinator_key.as_bytes());
            hasher.update(worker_key.as_bytes());
            hasher.update(&bytes);
            hasher.finalize().into()
        })
    }

    /// Domain-separated cryptographic commitment hash for this receipt.
    pub fn commitment_hash(&self) -> Result<[u8; 32], &'static str> {
        let canonical = self.to_canonical_bytes()?;
        let mut hasher = Sha256::new();
        hasher.update(DOMAIN_RECEIPT_COMMIT_V1);
        hasher.update(&canonical);
        Ok(hasher.finalize().into())
    }

    /// Sign this receipt as coordinator for network `network`. Sets `coordinator` to the key's
    /// address first, since the signed bytes name it.
    pub fn sign_with(&mut self, signing_key: &PqSigningKey, network: NetworkId) {
        self.coordinator = signing_key.address();
        self.signature = signing_key
            .sign(&self.canonical_sign_bytes(network))
            .to_hex();
    }

    /// Bytes the worker signs for network `network`: the same fields under the worker domain.
    pub fn worker_sign_bytes(&self, network: NetworkId) -> Vec<u8> {
        self.sign_bytes_under(DOMAIN_RECEIPT_WORKER_SIGN_V4, network)
    }

    /// Sign this receipt, for network `network`, as the worker whose owner account holds
    /// `signing_key`.
    pub fn sign_as_worker(&mut self, signing_key: &PqSigningKey, network: NetworkId) {
        self.worker_signature = signing_key.sign(&self.worker_sign_bytes(network)).to_hex();
    }

    /// Verify the worker signature, made for network `network`, against the key registered for
    /// the worker's owner address.
    pub fn verify_worker_signature(
        &self,
        worker_key: &PqPublicKey,
        network: NetworkId,
    ) -> Result<(), &'static str> {
        if self.worker_signature.is_empty() {
            return Err("missing worker signature");
        }
        verify_hex(
            worker_key,
            &self.worker_signature,
            &self.worker_sign_bytes(network),
        )
        .map_err(|_| "worker signature verification failed")
    }

    /// Verify the coordinator signature, made for network `network`, against `coordinator_key`:
    /// the genesis key of the coordinator the receipt names (`ProtocolParams::coordinator_key`).
    pub fn verify_signature(
        &self,
        network: NetworkId,
        coordinator_key: &PqPublicKey,
    ) -> Result<(), &'static str> {
        if self.version != PROTOCOL_ENCODING_VERSION {
            return Err("unsupported receipt encoding version");
        }
        if self.signature.is_empty() {
            return Err("missing coordinator signature");
        }
        if coordinator_key.address() != self.coordinator {
            return Err("coordinator is not the address of the coordinator key");
        }
        verify_hex(
            coordinator_key,
            &self.signature,
            &self.canonical_sign_bytes(network),
        )
        .map_err(|_| "coordinator signature verification failed")
    }
}

/// Verify a hex-encoded hybrid signature by `key` over `message`.
fn verify_hex(key: &PqPublicKey, signature_hex: &str, message: &[u8]) -> Result<(), ()> {
    let signature = PqSignature::from_hex(signature_hex).map_err(|_| ())?;
    key.verify(message, &signature).map_err(|_| ())
}

/// Payload of a transaction to `system:allowance` (TODO 8.5.1): the sender (a client account)
/// records an amount for `coordinator`; setting it again replaces it (0 revokes). Receipts settle
/// from the job's prepaid escrow ([`EscrowReserve`]) and neither read nor spend the allowance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowanceAction {
    /// Coordinator address (`crate::crypto::PqPublicKey::address`).
    pub coordinator: String,
    pub amount: u64,
}

impl AllowanceAction {
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
}

/// Prepaid job escrow (SOW §7 `InferenceJob.escrow_amount`, REWARDS §6).
///
/// `tx.amount` is the amount locked out of the client's balance. Settlement pays the verified
/// job cost from this lock and refunds the rest; a proven challenge refunds all of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscrowReserve {
    pub job_id: String,
    pub max_tokens: u64,
    pub model_id: String,
    pub request_hash: String,
    pub assigned_worker: String,
}

impl EscrowReserve {
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
}

/// Client cancels an unused Open escrow and recovers the locked prepay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EscrowCancel {
    pub job_id: String,
}

impl EscrowCancel {
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
}

/// Lifecycle of a prepaid job escrow.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EscrowStatus {
    /// Funds are locked and no receipt has reserved them.
    Open,
    /// A receipt anchored this job; funds stay locked until finalization.
    Reserved,
    /// Job cost was paid to the worker and any remainder refunded.
    Settled,
    /// Full prepay returned: unused at epoch close, client cancel, or upheld challenge.
    Refunded,
}

/// On-chain escrow record for one job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobEscrow {
    pub client: String,
    pub amount: u64,
    pub max_tokens: u64,
    pub model_id: String,
    pub request_hash: String,
    pub assigned_worker: String,
    pub status: EscrowStatus,
    /// Accounting epoch that locked the funds. Unused Open locks refund when that epoch closes.
    #[serde(default)]
    pub epoch_id: u64,
}

impl JobEscrow {
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

/// Why a submitted receipt is disputed (SOW §8.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChallengeReason {
    /// Anchored `proof_hash` is not the hash of the receipt fields. Never upheld: every validator
    /// checks it before the receipt is anchored, and the stored job lacks the worker key needed to
    /// check it again.
    HashMismatch,
    /// A required signature does not verify. Never upheld, for the same reason: signatures are
    /// checked before the receipt is anchored and are not stored with the job.
    InvalidSignature,
    /// Token count, price, or escrow max is inconsistent.
    TokenInconsistency,
    /// Worker, model, request hash, or client does not match the escrowed job.
    AssignmentMismatch,
    /// The coordinator who co-signed the receipt withdraws it during the window.
    CoordinatorRetract,
}

/// Challenge a submitted receipt during the challenge window (SOW §8.3).
///
/// Anyone may file one. It is upheld only when the reason is true of the stored job, so an
/// unsupported allegation does not freeze payment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeAction {
    pub task_id: String,
    pub reason: ChallengeReason,
}

impl ChallengeAction {
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
}

/// Receipt recorded at submission and settled, or refunded, at epoch finalization.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingJob {
    pub task_id: String,
    pub client: String,
    pub worker_id: String,
    pub owner: String,
    pub coordinator: String,
    pub tokens: u64,
    pub cost: u64,
    pub model_id: String,
    pub request_hash: String,
    pub response_stream_hash: String,
    pub epoch_id: u64,
    pub timestamp_start: u64,
    pub timestamp_end: u64,
    pub price_per_token: u64,
    pub proof_hash: String,
    /// Unix seconds of the block that anchored the receipt.
    pub submitted_at: u64,
    pub challenged: bool,
}

impl PendingJob {
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

/// Whether `reason` is proven for this submitted job (SOW §8.3). Unproven challenges do nothing.
pub fn challenge_upheld(
    job: &PendingJob,
    escrow: &JobEscrow,
    reason: &ChallengeReason,
    challenger_is_receipt_coordinator: bool,
) -> bool {
    match reason {
        // The stored job no longer carries the worker public key (owner decision 2026-12-22),
        // so the receipt anchor cannot be recomputed here. Admission already bound `proof_hash`
        // to the anchor of a receipt signed by the registered worker key, and the stored fields
        // are copied from that receipt, so a mismatch is not provable from the job record.
        ChallengeReason::HashMismatch => false,
        ChallengeReason::InvalidSignature => false,
        ChallengeReason::TokenInconsistency => {
            job.tokens == 0
                || job.price_per_token == 0
                || job.cost != job.tokens.saturating_mul(job.price_per_token)
                || job.tokens > escrow.max_tokens
        }
        ChallengeReason::AssignmentMismatch => {
            job.worker_id != escrow.assigned_worker
                || job.model_id != escrow.model_id
                || job.request_hash != escrow.request_hash
                || job.client != escrow.client
        }
        ChallengeReason::CoordinatorRetract => challenger_is_receipt_coordinator,
    }
}

/// Default pacemaker epoch length in views (TODO 8.5.2 F2; owner decision 2026-11-12).
pub const DEFAULT_CONSENSUS_EPOCH_LENGTH: u32 = 1;
/// Largest pacemaker epoch length a genesis may set: a failed view can wait up to
/// `epoch_length × max_view_time`, so any value above 1 brings back part of the F2 stall; 10 is
/// the pre-8.5.2 default.
pub const MAX_CONSENSUS_EPOCH_LENGTH: u32 = 10;

/// Most rewards the protocol ever mints (owner decision 2026-12-22): 600 million MIR over all
/// epochs, in base units. A consensus constant, not a genesis parameter.
pub const MAX_EMISSION: u64 = 600_000_000 * MIR;

/// Largest per-epoch reward budget a genesis may set.
pub const MAX_EPOCH_REWARD_BUDGET: u64 = MAX_EMISSION;

/// Most records a genesis may let one block settle: twice the default. A larger value would bring
/// back what the limit exists to prevent, a settlement block that outlasts the view time.
pub const MAX_CLOSE_RECORDS_PER_BLOCK: u64 = 20_000;

/// Protocol parameters fixed at genesis (TODO 8.5.1; owner decision 2026-11-12). Stored in
/// genesis state, so the genesis commitment covers them; changing them needs a new genesis.
/// Encoded with serde_json in field order: add fields only at the end, and expect any added
/// field to change the genesis hash of existing chains.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolParams {
    /// Coordinator public keys (hex) allowed to co-sign compute receipts (ADR-0009).
    #[serde(default)]
    pub coordinators: Vec<String>,
    /// Governance public keys (hex) allowed to slash worker bonds and close epochs.
    #[serde(default)]
    pub governance: Vec<String>,
    /// Price of one output token, debited from the client and paid to the worker (REWARDS §6).
    #[serde(default = "default_price_per_token")]
    pub price_per_token: u64,
    /// Protocol reward minted for each epoch (ADR-0004: 5M MIR per month ≈ 6 845 per 60-minute
    /// epoch); undistributed amounts roll over to the next epoch.
    #[serde(default = "default_epoch_reward_budget")]
    pub epoch_reward_budget: u64,
    /// Minimum epoch length in seconds of block time (REWARDS §2.1: 3600). An epoch can close
    /// only this long after it began, so at most one reward budget is minted per period.
    #[serde(default = "default_epoch_seconds")]
    pub epoch_seconds: u64,
    /// Pacemaker epoch length in views, a consensus parameter every validator must share
    /// (TODO 8.5.2 F2). Fixed at genesis so validators of one chain cannot disagree on it.
    #[serde(default = "default_consensus_epoch_length")]
    pub consensus_epoch_length: u32,
    /// Fixed part of the protocol minimum fee of a transaction (owner decision 2026-12-05,
    /// option B): a transaction must pay at least `fee_base + fee_per_byte × its encoded size`
    /// (`Transaction::encoded_len`). Validators enforce it, so it is the same on every node; a
    /// node may still ask more (`mempool` `min_fee`). Zero unless economics sets it.
    #[serde(default)]
    pub fee_base: u64,
    /// Per-byte part of the protocol minimum fee: a hybrid signature makes a transaction
    /// several KB, and fees scale with the bytes validators store (vault ADR-0018).
    #[serde(default)]
    pub fee_per_byte: u64,
    /// How long workers may anchor receipts after the epoch starts (REWARDS §2.1, e.g. 40 min).
    #[serde(default = "default_submit_window_seconds")]
    pub submit_window_seconds: u64,
    /// How long a submitted receipt can be challenged (REWARDS §2.1, e.g. 10–20 min).
    #[serde(default = "default_challenge_window_seconds")]
    pub challenge_window_seconds: u64,
    /// Cap on the worker slash, in basis points. The applied penalty is
    /// `min(10%, max_slash_bps)` of the slashable bond (ADR-0007, SOW §5.3).
    #[serde(default = "default_max_slash_bps")]
    pub max_slash_bps: u64,
    /// Records a closed epoch settles per block (owner decision 2026-12-22: 10 000; re-measure on
    /// the slowest validator before mainnet). A task is one record, whatever became of it, and
    /// so is each worker to pay or to return bond to: an hour of the planned 74 tasks/s is
    /// 266 400 records, 27 blocks. Bounding the work per block keeps a settlement inside the view
    /// time for any epoch size.
    #[serde(default = "default_close_records_per_block")]
    pub close_records_per_block: u64,
}

fn default_consensus_epoch_length() -> u32 {
    DEFAULT_CONSENSUS_EPOCH_LENGTH
}

fn default_price_per_token() -> u64 {
    MIR
}

fn default_epoch_reward_budget() -> u64 {
    6_845 * MIR
}

fn default_epoch_seconds() -> u64 {
    3_600
}

fn default_submit_window_seconds() -> u64 {
    40 * 60
}

fn default_challenge_window_seconds() -> u64 {
    15 * 60
}

fn default_max_slash_bps() -> u64 {
    WORKER_BASE_SLASH_BPS
}

fn default_close_records_per_block() -> u64 {
    10_000
}

impl Default for ProtocolParams {
    fn default() -> Self {
        Self {
            coordinators: Vec::new(),
            governance: Vec::new(),
            price_per_token: default_price_per_token(),
            epoch_reward_budget: default_epoch_reward_budget(),
            epoch_seconds: default_epoch_seconds(),
            consensus_epoch_length: default_consensus_epoch_length(),
            fee_base: 0,
            fee_per_byte: 0,
            submit_window_seconds: default_submit_window_seconds(),
            challenge_window_seconds: default_challenge_window_seconds(),
            max_slash_bps: default_max_slash_bps(),
            close_records_per_block: default_close_records_per_block(),
        }
    }
}

/// The key in `keys` (hex) whose address is `address`; unparsable entries never match
/// (`ProtocolParams::validate` refuses them at genesis). Parsed keys come from
/// [`parsed_param_key`], so a lookup per transaction or receipt no longer decodes and hashes
/// every listed key (review finding, 2026-12-05).
fn key_with_address(keys: &[String], address: &str) -> Option<PqPublicKey> {
    keys.iter()
        .filter_map(|key| parsed_param_key(key))
        .find(|(key_address, _)| key_address == address)
        .map(|(_, key)| key)
}

/// Most distinct hex keys [`parsed_param_key`] remembers. Genesis lists a handful of
/// coordinator and governance keys; the bound only matters if something else ever calls it.
const PARAM_KEY_CACHE_CAPACITY: usize = 64;

/// `hex_key` parsed, with its address, memoized per process. Parsing is a pure function of the
/// string, so a cached answer is the answer parsing would give. When the cache is full it is
/// cleared, which only costs a re-parse.
fn parsed_param_key(hex_key: &str) -> Option<(String, PqPublicKey)> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock, PoisonError};
    type Parsed = Option<(String, PqPublicKey)>;
    static CACHE: OnceLock<Mutex<HashMap<String, Parsed>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Mutex::default);
    // Every mutation completes before the guard drops, so a poisoned map is consistent.
    if let Some(hit) = cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(hex_key)
    {
        return hit.clone();
    }
    let parsed = PqPublicKey::from_hex(hex_key)
        .ok()
        .map(|key| (key.address(), key));
    let mut map = cache.lock().unwrap_or_else(PoisonError::into_inner);
    if map.len() >= PARAM_KEY_CACHE_CAPACITY {
        map.clear();
    }
    map.insert(hex_key.to_owned(), parsed.clone());
    parsed
}

/// The first characters of a long hex key, for error messages.
fn abbreviate(key: &str) -> String {
    const SHOWN: usize = 16;
    match key.get(..SHOWN) {
        Some(prefix) if key.len() > SHOWN => format!("{prefix}…"),
        _ => key.to_string(),
    }
}

/// Run-time fallback for unreadable stored parameters: they were readable at startup, so only
/// disk corruption gets here. Logged once per process (readers run per block and per request).
pub fn default_params_after_corruption(error: String) -> ProtocolParams {
    static LOGGED: std::sync::Once = std::sync::Once::new();
    LOGGED.call_once(|| {
        tracing::error!(
            %error,
            key = "params:protocol",
            "stored protocol parameters became unreadable after start; using defaults \
             (no coordinators or governance): restore or recreate the store"
        );
    });
    ProtocolParams::default()
}

impl ProtocolParams {
    /// Parameters as stored in chain state: defaults when absent (a store without them), an
    /// error when present but unreadable. Genesis writes them once; unreadable bytes mean a
    /// corrupt store or an incompatible format change, never a reason to run on defaults
    /// (TODO 8.5.1 open item 4).
    pub fn from_stored(raw: Option<&[u8]>) -> Result<Self, String> {
        raw.map_or_else(
            || Ok(Self::default()),
            |bytes| {
                serde_json::from_slice(bytes)
                    .map_err(|e| format!("stored protocol parameters are unreadable: {e}"))
            },
        )
    }

    /// Whether `address` belongs to an authorized receipt coordinator.
    pub fn is_coordinator(&self, address: &str) -> bool {
        self.coordinator_key(address).is_some()
    }

    /// The genesis public key of the coordinator at `address`, if it is one.
    pub fn coordinator_key(&self, address: &str) -> Option<PqPublicKey> {
        key_with_address(&self.coordinators, address)
    }

    /// Whether `address` belongs to a governance key.
    pub fn is_governance(&self, address: &str) -> bool {
        key_with_address(&self.governance, address).is_some()
    }

    /// The protocol minimum fee of a transaction `encoded_len` bytes long; `None` past `u64`
    /// (`validate` keeps it within range for any transaction a block can hold).
    #[must_use]
    pub fn min_fee(&self, encoded_len: usize) -> Option<u64> {
        let bytes = u64::try_from(encoded_len).ok()?;
        self.fee_per_byte
            .checked_mul(bytes)?
            .checked_add(self.fee_base)
    }

    /// Keys are hybrid public keys (`crate::crypto`, lowercase hex), unique within and across the
    /// two lists (one key, one role); the price and the epoch budget are positive, and the
    /// budget is small enough that rolled-over budgets cannot overflow for an implausible number
    /// of epochs.
    pub fn validate(&self) -> Result<(), String> {
        if self.price_per_token == 0 {
            return Err("price_per_token must be positive".into());
        }
        if self.epoch_seconds == 0 {
            return Err("epoch_seconds must be positive".into());
        }
        if self.submit_window_seconds == 0 {
            return Err("submit_window_seconds must be positive".into());
        }
        if self.challenge_window_seconds == 0 {
            return Err("challenge_window_seconds must be positive".into());
        }
        if self.max_slash_bps == 0 || self.max_slash_bps > 10_000 {
            return Err("max_slash_bps must be in 1..=10000".into());
        }
        if !(1..=MAX_CLOSE_RECORDS_PER_BLOCK).contains(&self.close_records_per_block) {
            return Err(format!(
                "close_records_per_block must be in 1..={MAX_CLOSE_RECORDS_PER_BLOCK}"
            ));
        }
        if !(1..=MAX_CONSENSUS_EPOCH_LENGTH).contains(&self.consensus_epoch_length) {
            return Err(format!(
                "consensus_epoch_length must be in 1..={MAX_CONSENSUS_EPOCH_LENGTH}"
            ));
        }
        if self.epoch_reward_budget == 0 || self.epoch_reward_budget > MAX_EPOCH_REWARD_BUDGET {
            return Err(format!(
                "epoch_reward_budget must be in 1..={MAX_EPOCH_REWARD_BUDGET}"
            ));
        }
        if self
            .min_fee(crate::app::chain_app::MAX_BLOCK_BYTES)
            .is_none()
        {
            return Err("fee_base + fee_per_byte × MAX_BLOCK_BYTES must fit in u64".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for (role, keys) in [
            ("coordinator", &self.coordinators),
            ("governance", &self.governance),
        ] {
            for key in keys {
                let parsed = PqPublicKey::from_hex(key).map_err(|e| {
                    format!(
                        "{role} key {} is not a hybrid public key: {e}",
                        abbreviate(key)
                    )
                })?;
                if !seen.insert(parsed.address()) {
                    return Err(format!(
                        "{role} key {} is listed twice (one key, one role)",
                        abbreviate(key)
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }
}

/// Event emitted when a block is committed (finalized by consensus).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitEvent {
    pub block_hash: String,
    pub timestamp_secs: u64,
    pub tx_count: usize,
    pub receipt_count: usize,
    /// Height of the committed block (absent if it could not be read).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u64>,
}

/// Consolidated block payload containing transactions, PoCC receipts, and deterministic state commitment root.
///
/// A block carries it as two data items (owner decision 2026-12-05): the **body**, every field
/// with signatures left empty plus the witness root, and the **witness**, the signatures in
/// block order. The block's data hash commits to the body only, and the body to the witness
/// through `witness_root`, so validators can drop old witnesses and keep a verifiable chain of
/// blocks and transactions (`docs/adr/proposal-post-quantum-signatures.md` §11).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlockPayload {
    #[serde(default = "default_protocol_version")]
    pub version: u8,
    pub transactions: Vec<Transaction>,
    pub compute_receipts: Vec<ComputeReceipt>,
    /// Deterministic state commitment root over the candidate state updates produced by this block (PRD R04).
    #[serde(default)]
    pub state_root: [u8; 32],
    /// Proposer's wall-clock time in Unix milliseconds (TODO 8.5.1). Strictly after the
    /// parent's; validators also bound how far it may run ahead of their clock.
    #[serde(default)]
    pub timestamp_ms: u64,
    /// The witness root a decoded body carries, until its witness is attached
    /// ([`Self::attach_witness`]); `None` for a payload whose signatures are present, which
    /// encoding computes the root from. A payload with `Some` has no signatures: they were
    /// pruned or not supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detached_witness_root: Option<[u8; 32]>,
}

impl Default for BlockPayload {
    fn default() -> Self {
        Self {
            version: PROTOCOL_ENCODING_VERSION,
            transactions: Vec::new(),
            compute_receipts: Vec::new(),
            state_root: [0u8; 32],
            timestamp_ms: 0,
            detached_witness_root: None,
        }
    }
}

/// Canonical bytes of an empty witness: magic, version and a zero count.
pub const EMPTY_WITNESS_BYTES: usize = 4 + 1 + 4;
/// Canonical bytes of an empty body: magic, version, state root, witness root, timestamp and
/// the two item counts.
pub const EMPTY_BODY_BYTES: usize = 4 + 1 + 32 + 32 + 8 + 4 + 4;

impl BlockPayload {
    pub fn new(transactions: Vec<Transaction>, compute_receipts: Vec<ComputeReceipt>) -> Self {
        Self {
            transactions,
            compute_receipts,
            ..Self::default()
        }
    }

    pub fn with_timestamp_ms(mut self, timestamp_ms: u64) -> Self {
        self.timestamp_ms = timestamp_ms;
        self
    }

    pub fn with_state_root(mut self, state_root: [u8; 32]) -> Self {
        self.state_root = state_root;
        self
    }

    /// Whether this payload's signatures are absent (decoded from a body alone).
    #[must_use]
    pub fn is_witness_detached(&self) -> bool {
        self.detached_witness_root.is_some()
    }

    /// The witness: every transaction signature, then each receipt's coordinator and worker
    /// signatures, in block order, as raw bytes.
    pub fn to_witness_bytes(&self) -> Result<Vec<u8>, &'static str> {
        if self.version != PROTOCOL_ENCODING_VERSION {
            return Err("unsupported block payload encoding version");
        }
        if self.is_witness_detached() {
            return Err("block payload has no witness");
        }
        let count = self.transactions.len() + 2 * self.compute_receipts.len();
        let mut buf = Vec::new();
        buf.extend_from_slice(WITNESS_MAGIC);
        buf.push(self.version);
        buf.extend_from_slice(&(count as u32).to_be_bytes());
        for tx in &self.transactions {
            write_length_prefixed(
                &mut buf,
                &decode_hex_field(&tx.signature, "invalid hex in signature")?,
            );
        }
        for receipt in &self.compute_receipts {
            for signature in [&receipt.signature, &receipt.worker_signature] {
                write_length_prefixed(
                    &mut buf,
                    &decode_hex_field(signature, "invalid hex in signature")?,
                );
            }
        }
        Ok(buf)
    }

    /// Domain-separated hash of a witness's canonical bytes.
    #[must_use]
    pub fn witness_root_of(witness: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(DOMAIN_WITNESS_COMMIT_V1);
        hasher.update(witness);
        hasher.finalize().into()
    }

    /// Body and witness, the two data items of a block, encoding the witness once.
    pub fn to_body_and_witness(&self) -> Result<(Vec<u8>, Vec<u8>), &'static str> {
        let witness = self.to_witness_bytes()?;
        let body = self.encode_body(Self::witness_root_of(&witness))?;
        Ok((body, witness))
    }

    /// Encode the block body into versioned canonical binary format: signatures empty, the
    /// witness root in their place.
    pub fn to_canonical_bytes(&self) -> Result<Vec<u8>, &'static str> {
        match self.detached_witness_root {
            Some(root) => self.encode_body(root),
            None => Ok(self.to_body_and_witness()?.0),
        }
    }

    fn encode_body(&self, witness_root: [u8; 32]) -> Result<Vec<u8>, &'static str> {
        if self.version != PROTOCOL_ENCODING_VERSION {
            return Err("unsupported block payload encoding version");
        }
        let mut buf = Vec::new();
        buf.extend_from_slice(BLOCK_MAGIC);
        buf.push(self.version);
        buf.extend_from_slice(&self.state_root);
        buf.extend_from_slice(&witness_root);
        buf.extend_from_slice(&self.timestamp_ms.to_be_bytes());
        buf.extend_from_slice(&(self.transactions.len() as u32).to_be_bytes());
        for tx in &self.transactions {
            write_length_prefixed(&mut buf, &tx.to_body_bytes()?);
        }
        buf.extend_from_slice(&(self.compute_receipts.len() as u32).to_be_bytes());
        for receipt in &self.compute_receipts {
            write_length_prefixed(&mut buf, &receipt.to_body_bytes()?);
        }
        Ok(buf)
    }

    /// Decode a block body from versioned canonical binary format, rejecting unsupported
    /// versions, malformed inner entries, signatures in the body, or trailing bytes. The result
    /// has no signatures until [`Self::attach_witness`].
    pub fn from_canonical_bytes(mut input: &[u8]) -> Result<Self, &'static str> {
        if input.len() < 4 || &input[..4] != BLOCK_MAGIC {
            return Err("invalid block payload canonical magic");
        }
        input = &input[4..];
        let version = read_u8(&mut input)?;
        if version != PROTOCOL_ENCODING_VERSION {
            return Err("unsupported block payload encoding version");
        }
        let state_root =
            read_array32(&mut input, "unexpected end of canonical input (state_root)")?;
        let witness_root = read_array32(
            &mut input,
            "unexpected end of canonical input (witness_root)",
        )?;
        let timestamp_ms = read_u64(&mut input)?;
        let tx_count = read_u32(&mut input)? as usize;
        // Each item needs at least its length prefix, so a count the input cannot hold is
        // refused before reading; allocation grows with what is actually read (blocks are
        // bounded by bytes, not by item count: 8 MiB, owner decision 2026-11-13).
        if tx_count > input.len() / LENGTH_PREFIX_BYTES {
            return Err("block transaction count exceeds payload length");
        }
        let mut transactions = Vec::with_capacity(tx_count.min(PREALLOCATED_ITEMS));
        for _ in 0..tx_count {
            let raw_tx = read_length_prefixed_bytes(&mut input)?;
            let tx = Transaction::from_canonical_bytes(&raw_tx)?;
            if !tx.signature.is_empty() {
                return Err("signature in a block body");
            }
            transactions.push(tx);
        }
        let receipt_count = read_u32(&mut input)? as usize;
        if receipt_count > input.len() / LENGTH_PREFIX_BYTES {
            return Err("block receipt count exceeds payload length");
        }
        let mut compute_receipts = Vec::with_capacity(receipt_count.min(PREALLOCATED_ITEMS));
        for _ in 0..receipt_count {
            let raw_rcpt = read_length_prefixed_bytes(&mut input)?;
            let receipt = ComputeReceipt::from_canonical_bytes(&raw_rcpt)?;
            if !receipt.signature.is_empty() || !receipt.worker_signature.is_empty() {
                return Err("signature in a block body");
            }
            compute_receipts.push(receipt);
        }
        if !input.is_empty() {
            return Err("noncanonical trailing bytes in block payload");
        }
        Ok(Self {
            version,
            transactions,
            compute_receipts,
            state_root,
            timestamp_ms,
            detached_witness_root: Some(witness_root),
        })
    }

    /// Fill in the signatures from `witness`, which must be canonical and hash to the body's
    /// witness root.
    pub fn attach_witness(&mut self, mut witness: &[u8]) -> Result<(), &'static str> {
        let Some(root) = self.detached_witness_root else {
            return Err("block payload already has its witness");
        };
        if Self::witness_root_of(witness) != root {
            return Err("witness does not match the block's witness root");
        }
        if witness.len() < 4 || &witness[..4] != WITNESS_MAGIC {
            return Err("invalid witness canonical magic");
        }
        witness = &witness[4..];
        if read_u8(&mut witness)? != self.version {
            return Err("unsupported witness encoding version");
        }
        let count = read_u32(&mut witness)? as usize;
        if count != self.transactions.len() + 2 * self.compute_receipts.len() {
            return Err("witness count does not match the block's items");
        }
        let mut next = || read_length_prefixed_bytes(&mut witness).map(hex::encode);
        let mut signatures = Vec::with_capacity(count.min(PREALLOCATED_ITEMS));
        for _ in 0..count {
            signatures.push(next()?);
        }
        if !witness.is_empty() {
            return Err("noncanonical trailing bytes in witness");
        }
        let mut signatures = signatures.into_iter();
        for tx in &mut self.transactions {
            tx.signature = signatures.next().unwrap_or_default();
        }
        for receipt in &mut self.compute_receipts {
            receipt.signature = signatures.next().unwrap_or_default();
            receipt.worker_signature = signatures.next().unwrap_or_default();
        }
        self.detached_witness_root = None;
        Ok(())
    }

    /// Domain-separated cryptographic commitment hash for this block payload: the hash of its
    /// body, which commits to the witness through the witness root.
    pub fn commitment_hash(&self) -> Result<[u8; 32], &'static str> {
        Ok(Self::commitment_hash_of_canonical(
            &self.to_canonical_bytes()?,
        ))
    }

    /// [`Self::commitment_hash`] of a payload already in canonical bytes, without encoding it
    /// again. Callers must know `canonical` is this payload's canonical encoding.
    #[must_use]
    pub(crate) fn commitment_hash_of_canonical(canonical: &[u8]) -> [u8; 32] {
        let mut hasher = Sha256::new();
        hasher.update(DOMAIN_BLOCK_COMMIT_V1);
        hasher.update(canonical);
        hasher.finalize().into()
    }

    /// The canonical body (see [`Self::to_canonical_bytes`]).
    pub fn to_bytes(&self) -> Vec<u8> {
        self.to_canonical_bytes()
            .expect("canonical block payload serialization failed")
    }

    /// Decode a body (see [`Self::from_canonical_bytes`]); signatures stay detached.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, &'static str> {
        Self::from_canonical_bytes(bytes)
    }

    /// The proposer timestamp of a canonical body, read at its fixed offset without decoding the
    /// items (the body may be megabytes). `None` unless the magic and version match.
    #[must_use]
    pub fn peek_timestamp_ms(body: &[u8]) -> Option<u64> {
        const AT: usize = 4 + 1 + 32 + 32;
        if body.get(..4)? != BLOCK_MAGIC || *body.get(4)? != PROTOCOL_ENCODING_VERSION {
            return None;
        }
        Some(u64::from_be_bytes(body.get(AT..AT + 8)?.try_into().ok()?))
    }

    /// Decode a block's data items: the body, and the witness when present (validators drop
    /// it from old blocks).
    pub fn from_data_items(body: &[u8], witness: Option<&[u8]>) -> Result<Self, &'static str> {
        let mut payload = Self::from_canonical_bytes(body)?;
        if let Some(witness) = witness {
            payload.attach_witness(witness)?;
        }
        Ok(payload)
    }
}

fn read_array32(input: &mut &[u8], short: &'static str) -> Result<[u8; 32], &'static str> {
    if input.len() < 32 {
        return Err(short);
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&input[..32]);
    *input = &input[32..];
    Ok(out)
}

/// On-chain account state for balances and replay protection.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AccountState {
    pub balance: u64,
    pub nonce: u64,
}

impl AccountState {
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

/// GPU Worker metadata in MIRASET decentralized compute network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct WorkerInfo {
    pub worker_id: String,
    pub stake: u64,
    pub completed_tasks: u64,
    pub rewards_accumulated: u64,
    pub active: bool,
    /// Available VRAM in GiB for capacity scoring (PoCC).
    #[serde(default = "default_vram_gib")]
    pub vram_gib: u64,
    /// Historical uptime in basis points (e.g. 9850 = 98.50%) in [0, 10000].
    #[serde(default = "default_uptime_bps")]
    pub uptime_bps: u64,
    /// Verified output tokens settled for the epoch being settled that earn a reward; zero
    /// again once it is paid.
    #[serde(default)]
    pub epoch_tokens: u64,
    /// The latest epoch in whose settlement a task of this worker settled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settled_epoch: Option<u64>,
    /// Owner/operator address holding the bond and receiving withdrawals.
    #[serde(default)]
    pub owner_address: String,
    /// Network endpoint or multiaddr for direct peer job dispatch (optional).
    #[serde(default)]
    pub endpoint: String,
    /// Bond withdrawn with `Unbond` but not yet paid out: it stays slashable and is released to
    /// the owner when the epoch it was unbonded in has settled (TODO 8.5.1), so unbonding cannot
    /// outrun a slash.
    #[serde(default)]
    pub unbonding: u64,
    /// The latest epoch in which an unbonding began, and how much of `unbonding` began in it.
    /// The rest is older and is released first (`core::worker_epochs`).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub unbonding_epoch: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub unbonding_latest: u64,
    /// The latest epoch in which `active` changed, and what it was before that epoch: the
    /// settlement of the previous epoch goes by the older value.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub active_changed_epoch: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub active_before_change: bool,
    /// A signed capacity snapshot for `capacity_epoch` is on record (REWARDS §3.1–3.2).
    #[serde(default)]
    pub capacity_reported: bool,
    /// Epoch the snapshot applies to.
    #[serde(default)]
    pub capacity_epoch: u64,
    /// Measured uptime for `capacity_epoch`, in basis points.
    #[serde(default)]
    pub measured_uptime_bps: u64,
    /// Measured available VRAM for `capacity_epoch`, in GiB.
    #[serde(default)]
    pub measured_vram_gib: u64,
    /// A proven challenge or governance slash zeroed this worker's compute score for
    /// `penalized_epoch`, the latest such epoch (REWARDS §8: `P_i = 0`). The mark stays: it names
    /// an epoch, so it does not affect later ones.
    #[serde(default)]
    pub penalty_marked: bool,
    #[serde(default)]
    pub penalized_epoch: u64,
    /// The penalized epoch before `penalized_epoch`, which may still be settling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_penalized_epoch: Option<u64>,
}

/// Slash records kept per worker; older ones are dropped first (bounds state growth).
pub const MAX_SLASH_HISTORY: usize = 32;
/// Longest governance slash `reason`, in bytes: it is kept in the slash history.
pub const MAX_SLASH_REASON_BYTES: usize = 256;
/// Longest client-chosen identifier (account address, job, task, worker, model, hash, endpoint)
/// this node admits, in bytes. An admission rule, not a consensus rule: these strings become
/// state keys and entries of the per-epoch indexes, which every validator rewrites per block.
pub const MAX_IDENTIFIER_BYTES: usize = 256;

/// Why a worker was penalized.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SlashCause {
    /// `WorkerBondAction::Slash` by a genesis governance key.
    Governance { reason: String },
    /// An upheld challenge against one of the worker's receipts (SOW §8.3).
    Challenge {
        task_id: String,
        reason: ChallengeReason,
    },
}

/// One applied penalty, recorded in committed state (`slashes:{worker_id}`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashRecord {
    /// Accounting epoch the penalty applied to (`WorkerInfo::penalized_epoch`).
    pub epoch_id: u64,
    /// Block proposer time, Unix milliseconds.
    pub block_time_ms: u64,
    /// Bond burned; 0 when nothing was left to burn (the compute score is still zeroed).
    pub amount: u64,
    /// Active stake and unbonding bond left after the slash.
    pub stake_after: u64,
    pub unbonding_after: u64,
    pub cause: SlashCause,
}

impl WorkerInfo {
    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

fn default_vram_gib() -> u64 {
    24
}

fn default_uptime_bps() -> u64 {
    10000
}

/// Epoch-level PoCC reward distribution parameters (ADR-0004 & REWARDS.md).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpochRewardConfig {
    /// 60% compute pool split (basis points: 6000 / 10000).
    pub compute_split_bps: u64,
    /// 40% capacity pool split (basis points: 4000 / 10000).
    pub capacity_split_bps: u64,
    /// Minimum uptime in basis points to qualify for capacity rewards (e.g. 9000 = 90%).
    pub min_uptime_bps: u64,
    /// Saturation cap for VRAM contribution in GiB (e.g. 80 GiB).
    pub vram_cap_gib: u64,
    /// Whether uptime and VRAM are measured (REWARDS §3.1-3.2). Until signed measurements
    /// exist, self-reported values must not earn capacity rewards: the capacity pool is left
    /// undistributed and rolls over (§5.2 zero-denominator rule; owner decision 2026-11-12).
    pub capacity_measured: bool,
}

impl Default for EpochRewardConfig {
    fn default() -> Self {
        Self {
            compute_split_bps: 6000,
            capacity_split_bps: 4000,
            min_uptime_bps: 9000,
            vram_cap_gib: 80,
            capacity_measured: false,
        }
    }
}

/// Result of an epoch reward distribution calculation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpochRewardDistribution {
    pub total_reward: u64,
    pub compute_pool: u64,
    pub capacity_pool: u64,
    /// Reward per worker with a settled task, 0 if a penalty or leaving forfeited it. The chain
    /// state holds them one per entry (`MirasetApp::epoch_workers_key`), so this map is empty in
    /// the stored epoch; `MirasetNode::get_epoch` and the RPC fill it.
    pub worker_rewards: std::collections::BTreeMap<String, u64>,
    /// Part of `total_reward` not paid to any worker (no tokens, no measured capacity); it
    /// rolls over to the next epoch.
    #[serde(default)]
    pub undistributed: u64,
}

impl EpochRewardConfig {
    /// The compute and capacity pools of `total_budget`.
    pub fn split(&self, total_budget: u64) -> Result<(u64, u64), &'static str> {
        if self.compute_split_bps.checked_add(self.capacity_split_bps) != Some(10_000) {
            return Err("invalid reward pool split bps (must sum to 10000)");
        }
        let compute_pool =
            u64::try_from((total_budget as u128 * self.compute_split_bps as u128) / 10000)
                .map_err(|_| "compute pool overflow")?;
        let capacity_pool = total_budget
            .checked_sub(compute_pool)
            .ok_or("capacity pool underflow")?;
        Ok((compute_pool, capacity_pool))
    }

    /// Checked deterministic PoCC reward distribution across workers sorted by `worker_id`
    /// (PRD R04, ADR-0004, REWARDS.md).
    pub fn try_distribute(
        &self,
        total_budget: u64,
        workers: &[WorkerInfo],
    ) -> Result<EpochRewardDistribution, &'static str> {
        if self.vram_cap_gib == 0 {
            return Err("vram_cap_gib must be non-zero");
        }
        let (compute_pool, capacity_pool) = self.split(total_budget)?;

        // Sort workers deterministically by worker_id so remainder rounding is independent of input order.
        let mut sorted_workers: Vec<&WorkerInfo> = workers.iter().collect();
        sorted_workers.sort_by(|a, b| a.worker_id.cmp(&b.worker_id));

        let mut worker_rewards = std::collections::BTreeMap::new();
        for w in &sorted_workers {
            worker_rewards.insert(w.worker_id.clone(), 0u64);
        }

        // 1. Compute pool distribution: proportional to epoch_tokens
        // Only workers still bonded share the compute pool (TODO 8.5.1): unbonding does not
        // keep a claim on rewards; their tokens' share stays undistributed and rolls over.
        let mut total_tokens: u128 = 0;
        for w in sorted_workers.iter().filter(|w| w.active) {
            total_tokens = total_tokens
                .checked_add(w.epoch_tokens as u128)
                .ok_or("total epoch tokens overflow")?;
        }
        if total_tokens > 0 && compute_pool > 0 {
            let mut compute_allocated = 0u64;
            let active_workers: Vec<&WorkerInfo> = sorted_workers
                .iter()
                .copied()
                .filter(|w| w.active && w.epoch_tokens > 0)
                .collect();
            for (idx, w) in active_workers.iter().enumerate() {
                let share = if idx == active_workers.len() - 1 {
                    compute_pool
                        .checked_sub(compute_allocated)
                        .ok_or("compute pool remainder underflow")?
                } else {
                    let s = u64::try_from(
                        (compute_pool as u128 * w.epoch_tokens as u128) / total_tokens,
                    )
                    .map_err(|_| "compute share overflow")?;
                    compute_allocated = compute_allocated
                        .checked_add(s)
                        .ok_or("compute allocated overflow")?;
                    s
                };
                if let Some(r) = worker_rewards.get_mut(&w.worker_id) {
                    *r = r.checked_add(share).ok_or("worker reward overflow")?;
                }
            }
        }

        // 2. Capacity pool distribution:
        // ScoreVal = U^2 * (V / V_cap) with fixed-point precision in [0, 10000].
        let mut capacity_scores = Vec::with_capacity(sorted_workers.len());
        let mut total_capacity_score: u128 = 0;

        for w in &sorted_workers {
            if !self.capacity_measured || !w.active || w.uptime_bps < self.min_uptime_bps {
                capacity_scores.push(0u128);
                continue;
            }
            if w.uptime_bps > 10_000 {
                return Err("worker uptime_bps exceeds 10000");
            }

            let u = w.uptime_bps as u128; // in [0, 10000]
            let u_sq = (u * u) / 10000; // in [0, 10000]

            let capped_vram = w.vram_gib.min(self.vram_cap_gib) as u128;
            let v_norm = (capped_vram * 10000) / self.vram_cap_gib as u128; // in [0, 10000]

            let score = (u_sq * v_norm) / 10000;
            total_capacity_score = total_capacity_score
                .checked_add(score)
                .ok_or("total capacity score overflow")?;
            capacity_scores.push(score);
        }

        if total_capacity_score > 0 && capacity_pool > 0 {
            let eligible_workers: Vec<(&WorkerInfo, u128)> = sorted_workers
                .iter()
                .copied()
                .zip(capacity_scores)
                .filter(|(_, score)| *score > 0)
                .collect();

            let mut capacity_allocated = 0u64;
            for (idx, (w, score)) in eligible_workers.iter().enumerate() {
                let share = if idx == eligible_workers.len() - 1 {
                    capacity_pool
                        .checked_sub(capacity_allocated)
                        .ok_or("capacity pool remainder underflow")?
                } else {
                    let s = u64::try_from((capacity_pool as u128 * *score) / total_capacity_score)
                        .map_err(|_| "capacity share overflow")?;
                    capacity_allocated = capacity_allocated
                        .checked_add(s)
                        .ok_or("capacity allocated overflow")?;
                    s
                };
                if let Some(r) = worker_rewards.get_mut(&w.worker_id) {
                    *r = r.checked_add(share).ok_or("worker reward overflow")?;
                }
            }
        }

        let mut distributed = 0u64;
        for reward in worker_rewards.values() {
            distributed = distributed
                .checked_add(*reward)
                .ok_or("distributed rewards overflow")?;
        }
        let undistributed = total_budget
            .checked_sub(distributed)
            .ok_or("distributed more than the budget")?;
        Ok(EpochRewardDistribution {
            total_reward: total_budget,
            compute_pool,
            capacity_pool,
            worker_rewards,
            undistributed,
        })
    }

    /// Calculate PoCC rewards for a set of workers according to canonical ADR-0004 & REWARDS.md formulas:
    /// - ComputeReward_i = R_comp * T_i / Σ T_j
    /// - ScoreVal_i = (U_i / 10000)^2 * (min(V_i, V_cap) / V_cap)
    /// - CapacityReward_i = R_cap * ScoreVal_i / Σ ScoreVal_j
    pub fn distribute(&self, total_budget: u64, workers: &[WorkerInfo]) -> EpochRewardDistribution {
        self.try_distribute(total_budget, workers)
            .expect("reward distribution failed invariant check")
    }
}

/// Status of an accounting epoch in MIRASET L1 (ADR-0003 & REWARDS.md).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EpochStatus {
    /// Active submission window (~40 mins): workers submit compute receipts.
    Active,
    /// Challenge window (~10-20 mins): receipts can be disputed or audited.
    Challenge,
    /// Closing (owner decision 2026-12-22): the close transaction opened the next epoch and
    /// moved this one here. Each block settles at most `close_records_per_block` of its records
    /// from `close_cursor`; the block that settles the last one finalizes the epoch.
    Closing,
    /// Finalized: PoCC reward distribution is computed and settled on-chain.
    Finalized,
}

/// Metadata and state for an on-chain 60-minute accounting epoch (ADR-0003).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EpochInfo {
    pub epoch_id: u64,
    pub status: EpochStatus,
    /// Unix timestamp when epoch began.
    pub start_timestamp: u64,
    /// Total compute tokens settled during this epoch.
    pub total_tokens: u64,
    /// Total compute receipts submitted in this epoch.
    pub total_receipts: u64,
    /// Total protocol reward budget allocated for this epoch.
    pub reward_budget: u64,
    /// Finalized distribution (if finalized).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distribution: Option<EpochRewardDistribution>,
    /// Unix second before which this epoch's submitted receipts must not be finalized.
    /// Zero when nothing is awaiting the challenge window.
    #[serde(default)]
    pub pending_finalize_at: u64,
    /// Records settled since the epoch closed: its tasks, then the workers its settled tasks
    /// belong to, then the workers whose bond waited for it (`chain_app/settlement.rs`).
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub close_cursor: u64,
    /// The settled tokens that share the compute pool: of `total_tokens`, those of workers that
    /// were bonded when the epoch closed.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub eligible_tokens: u64,
    /// Of `eligible_tokens`, those already rewarded, and what they were paid.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub rewarded_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub rewards_paid: u64,
    /// Records the settlement had to leave as they were because they are missing, unreadable or
    /// inconsistent. Always zero unless the state is damaged.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub unsettled_records: u64,
    /// Rewards minted by all epochs up to and including this one, once it is finalized; at most
    /// [`MAX_EMISSION`].
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub emission_total: u64,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

impl EpochInfo {
    pub fn new(epoch_id: u64, start_timestamp: u64, reward_budget: u64) -> Self {
        Self {
            epoch_id,
            status: EpochStatus::Active,
            start_timestamp,
            total_tokens: 0,
            total_receipts: 0,
            reward_budget,
            distribution: None,
            pending_finalize_at: 0,
            close_cursor: 0,
            eligible_tokens: 0,
            rewarded_tokens: 0,
            rewards_paid: 0,
            unsettled_records: 0,
            emission_total: 0,
        }
    }

    /// Unix second from which this epoch may close: it lasted `epoch_seconds`, and every receipt
    /// in it has left its challenge window. `None` past `u64`.
    pub fn closable_at(&self, epoch_seconds: u64) -> Option<u64> {
        let end = self.start_timestamp.checked_add(epoch_seconds)?;
        Some(end.max(self.pending_finalize_at))
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, serde_json::Error> {
        serde_json::to_vec(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NET: NetworkId = NetworkId::from_bytes([7u8; 32]);
    const OTHER_NET: NetworkId = NetworkId::from_bytes([8u8; 32]);

    fn key(seed: u8) -> PqSigningKey {
        PqSigningKey::from_seed(&[seed; 32])
    }

    #[test]
    fn test_protocol_min_fee_scales_with_the_encoded_size() {
        let params = ProtocolParams {
            fee_base: 10,
            fee_per_byte: 3,
            ..ProtocolParams::default()
        };
        assert_eq!(params.min_fee(0), Some(10));
        assert_eq!(params.min_fee(100), Some(310));
        assert_eq!(ProtocolParams::default().min_fee(5_000), Some(0));

        let key = crate::crypto::PqSigningKey::from_seed(&[51u8; 32]);
        let network = NetworkId::from_bytes([0x51; 32]);
        let mut with_key = Transaction::new(key.address(), 0, "bob", 1, 0);
        with_key.sign_with(&key, network, true);
        let mut keyless = with_key.clone();
        keyless.sign_with(&key, network, false);
        let (long, short) = (
            with_key.encoded_len().unwrap(),
            keyless.encoded_len().unwrap(),
        );
        assert_eq!(long - short, crate::crypto::PUBLIC_KEY_BYTES);

        // Paying exactly the minimum passes, one less does not; the key costs its bytes.
        with_key.fee = params.min_fee(long).unwrap();
        assert!(with_key.pays_protocol_fee(&params));
        with_key.fee -= 1;
        assert!(!with_key.pays_protocol_fee(&params));
        keyless.fee = params.min_fee(short).unwrap();
        assert!(keyless.pays_protocol_fee(&params));
    }

    #[test]
    fn test_params_stored_before_fees_existed_load_with_zero_fees() {
        let mut old = serde_json::to_value(ProtocolParams::default()).unwrap();
        let map = old.as_object_mut().unwrap();
        map.remove("fee_base");
        map.remove("fee_per_byte");
        let bytes = serde_json::to_vec(&old).unwrap();
        let params = ProtocolParams::from_stored(Some(&bytes)).unwrap();
        assert_eq!((params.fee_base, params.fee_per_byte), (0, 0));
    }

    #[test]
    fn test_params_refuse_fees_that_overflow_for_a_full_block() {
        let overflowing = ProtocolParams {
            fee_per_byte: u64::MAX / 2,
            ..ProtocolParams::default()
        };
        assert!(overflowing.validate().unwrap_err().contains("fit in u64"));
        let base_overflow = ProtocolParams {
            fee_base: u64::MAX,
            fee_per_byte: 1,
            ..ProtocolParams::default()
        };
        assert!(base_overflow.validate().is_err());
        assert_eq!(ProtocolParams::default().validate(), Ok(()));
    }

    #[test]
    fn test_transaction_signature_roundtrip() {
        let key = key(11);
        let mut tx = Transaction::new("placeholder", 0, "bob", 100, 5);

        // Unsigned transactions must never verify.
        assert!(tx.verify_signature(NET, None).is_err());

        tx.sign_with(&key, NET, true);
        assert_eq!(tx.sender, key.address());
        assert_eq!(tx.pubkey, key.public_key().to_hex());
        assert!(tx.verify_signature(NET, None).is_ok());
        assert!(tx.verify_signature(NET, Some(key.public_key())).is_ok());
        assert!(tx.verify_signature(OTHER_NET, None).is_err());

        // Tampering with any signed field invalidates the signature.
        tx.amount = 999;
        assert!(tx.verify_signature(NET, None).is_err());
    }

    /// Without a key in the transaction, the signature verifies only against the sender's
    /// registered key; with neither, never.
    #[test]
    fn test_keyless_transaction_needs_the_registered_key() {
        let key = key(13);
        let mut tx = Transaction::new("placeholder", 1, "bob", 100, 5);
        tx.sign_with(&key, NET, false);
        assert!(tx.pubkey.is_empty());
        assert!(tx.verify_signature(NET, None).is_err());
        assert!(tx.verify_signature(NET, Some(key.public_key())).is_ok());
        // The registered key authorizes the address, but it did not sign this.
        assert!(
            tx.verify_signature(NET, Some(self::key(14).public_key()))
                .is_err()
        );
    }

    /// Once a key is registered it is the only one that authorizes the address (vault
    /// ADR-0021): after a rotation the original key, though it still hashes to the address,
    /// is refused carried or not, and the new key signs for the address it does not hash to.
    #[test]
    fn test_the_registered_key_is_the_only_authorizer() {
        let original = key(19);
        let rotated = key(20);
        let mut carried = Transaction::new("placeholder", 1, "bob", 100, 5);
        carried.sign_with(&original, NET, true);
        let mut keyless = Transaction::new("placeholder", 1, "bob", 100, 5);
        keyless.sign_with(&original, NET, false);
        for tx in [&carried, &keyless] {
            assert!(
                tx.verify_signature(NET, Some(original.public_key()))
                    .is_ok()
            );
            assert!(
                tx.verify_signature(NET, Some(rotated.public_key()))
                    .is_err()
            );
        }
        assert_eq!(
            carried.signer_key(Some(rotated.public_key())),
            Err("carried public key is not the sender's registered key")
        );

        let mut by_new = Transaction::new(original.address(), 2, "bob", 100, 5);
        by_new.signature = rotated.sign(&by_new.canonical_sign_bytes(NET)).to_hex();
        assert!(
            by_new
                .verify_signature(NET, Some(rotated.public_key()))
                .is_ok()
        );
        // Carrying the new key is fine once it is registered; never as a first use.
        by_new.pubkey = rotated.public_key().to_hex();
        by_new.signature = rotated.sign(&by_new.canonical_sign_bytes(NET)).to_hex();
        assert!(
            by_new
                .verify_signature(NET, Some(rotated.public_key()))
                .is_ok()
        );
        assert!(by_new.verify_signature(NET, None).is_err());
    }

    /// A carried key must hash to the sender; the registered key cannot override it.
    #[test]
    fn test_carried_key_must_match_the_sender_address() {
        let signer = key(12);
        let mut tx = Transaction::new("not-the-signer", 0, "bob", 100, 5);
        tx.sign_with(&signer, NET, true);
        // Force a mismatch between the claimed sender and the actual signing key.
        tx.sender = "0".repeat(64);
        assert!(tx.verify_signature(NET, None).is_err());
        assert!(tx.verify_signature(NET, Some(signer.public_key())).is_err());

        // Another key's signature with the victim's address and the attacker's carried key.
        let victim = key(15);
        let mut forged = Transaction::new(victim.address(), 0, "bob", 100, 5);
        forged.sign_with(&signer, NET, true);
        forged.sender = victim.address();
        assert!(forged.verify_signature(NET, None).is_err());
        assert!(
            forged
                .verify_signature(NET, Some(victim.public_key()))
                .is_err()
        );
    }

    /// Public key and signature travel as raw bytes in the canonical encoding and as lowercase
    /// hex in JSON; both round-trip, and the signature still verifies after decoding.
    #[test]
    fn test_signed_transaction_canonical_roundtrip() {
        let key = key(16);
        let mut tx = Transaction::new("placeholder", 0, "bob", 100, 5);
        tx.sign_with(&key, NET, true);
        let bytes = tx.to_canonical_bytes().unwrap();
        let back = Transaction::from_canonical_bytes(&bytes).unwrap();
        assert_eq!(back, tx);
        assert!(back.verify_signature(NET, None).is_ok());
        // Hex that is not hex, or not lowercase, cannot be encoded (so it has no digest).
        let mut broken = tx.clone();
        broken.signature = "zz".into();
        assert!(broken.to_canonical_bytes().is_err());
        let mut upper = tx.clone();
        upper.signature = upper.signature.to_uppercase();
        assert!(upper.canonical_digest(NET).is_none());
    }

    /// The carried key is signed: adding it to or stripping it from a signed transaction
    /// breaks the signature, so a relay cannot make a second valid variant.
    #[test]
    fn test_carried_key_is_covered_by_the_signature() {
        let key = key(18);
        let mut with_key = Transaction::new("placeholder", 1, "bob", 100, 5);
        with_key.sign_with(&key, NET, true);
        let mut stripped = with_key.clone();
        stripped.pubkey.clear();
        assert!(
            stripped
                .verify_signature(NET, Some(key.public_key()))
                .is_err()
        );
        let mut keyless = Transaction::new("placeholder", 1, "bob", 100, 5);
        keyless.sign_with(&key, NET, false);
        let mut added = keyless.clone();
        added.pubkey = key.public_key().to_hex();
        assert!(added.verify_signature(NET, None).is_err());
    }

    #[test]
    fn test_block_payload_serde_roundtrip() {
        let tx = Transaction::new("alice", 1, "bob", 500, 10);
        let receipt = ComputeReceipt::new(
            "task_101",
            "client_bob",
            "worker_gpu_a",
            "coordinator_main",
            "hash_llama_3",
            "proof_abc123",
            100,
            25,
            20,
        );

        let payload = BlockPayload::new(vec![tx], vec![receipt]);
        let (body, witness) = payload.to_body_and_witness().unwrap();
        let decoded =
            BlockPayload::from_data_items(&body, Some(&witness)).expect("decoding failed");
        assert_eq!(payload, decoded);
        // The body alone decodes too, with the witness root it commits to and no signatures,
        // and encodes back to the same body.
        let detached = BlockPayload::from_bytes(&body).unwrap();
        assert!(detached.is_witness_detached());
        assert_eq!(
            BlockPayload::peek_timestamp_ms(&body),
            Some(payload.timestamp_ms)
        );
        let stamped = payload.clone().with_timestamp_ms(1_234_567);
        assert_eq!(
            BlockPayload::peek_timestamp_ms(&stamped.to_bytes()),
            Some(1_234_567)
        );
        assert_eq!(BlockPayload::peek_timestamp_ms(b"MBLK"), None);
        assert_eq!(detached.to_bytes(), body);
        assert_eq!(
            detached.commitment_hash().unwrap(),
            payload.commitment_hash().unwrap()
        );
    }

    #[test]
    fn test_epoch_reward_distribution_60_40() {
        // 60% compute, 40% capacity, with measured capacity.
        let config = EpochRewardConfig {
            capacity_measured: true,
            ..EpochRewardConfig::default()
        };

        let w1 = WorkerInfo {
            worker_id: "worker_a".to_string(),
            stake: 1000,
            completed_tasks: 10,
            rewards_accumulated: 0,
            active: true,
            vram_gib: 40,
            uptime_bps: 9900, // 99%
            epoch_tokens: 120_000,
            owner_address: "owner_a".to_string(),
            endpoint: "10.0.0.1:8000".to_string(),
            unbonding: 0,
            capacity_reported: false,
            capacity_epoch: 0,
            measured_uptime_bps: 0,
            measured_vram_gib: 0,
            penalty_marked: false,
            penalized_epoch: 0,
            ..WorkerInfo::default()
        };

        let w2 = WorkerInfo {
            worker_id: "worker_b".to_string(),
            stake: 2000,
            completed_tasks: 8,
            rewards_accumulated: 0,
            active: true,
            vram_gib: 80,
            uptime_bps: 9500, // 95%
            epoch_tokens: 80_000,
            owner_address: "owner_b".to_string(),
            endpoint: "10.0.0.2:8000".to_string(),
            unbonding: 0,
            capacity_reported: false,
            capacity_epoch: 0,
            measured_uptime_bps: 0,
            measured_vram_gib: 0,
            penalty_marked: false,
            penalized_epoch: 0,
            ..WorkerInfo::default()
        };

        let total_budget = 3000; // 1800 compute, 1200 capacity
        let dist = config.distribute(total_budget, &[w1, w2]);

        assert_eq!(dist.compute_pool, 1800);
        assert_eq!(dist.capacity_pool, 1200);

        // Compute share: total 200k. w1 has 120k (60%), w2 has 80k (40%).
        // w1 compute = 1800 * 60% = 1080.
        // w2 compute = 1800 * 40% = 720.
        let reward_a = dist.worker_rewards.get("worker_a").copied().unwrap();
        let reward_b = dist.worker_rewards.get("worker_b").copied().unwrap();

        assert!(reward_a > 1080, "worker_a should get compute + capacity");
        assert!(reward_b > 720, "worker_b should get compute + capacity");
        assert_eq!(reward_a + reward_b, total_budget);
    }

    #[test]
    fn test_worker_bond_action_serde() {
        let action = WorkerBondAction::Register {
            worker_id: "worker_1".to_string(),
            bond_amount: 500,
            vram_gib: 48,
            endpoint: "127.0.0.1:9000".to_string(),
        };

        let bytes = action.to_bytes().unwrap();
        let decoded = WorkerBondAction::from_bytes(&bytes).unwrap();
        assert_eq!(action, decoded);

        let unbond = WorkerBondAction::Unbond {
            worker_id: "worker_1".to_string(),
            amount: 200,
        };
        let u_bytes = unbond.to_bytes().unwrap();
        let u_decoded = WorkerBondAction::from_bytes(&u_bytes).unwrap();
        assert_eq!(unbond, u_decoded);
    }

    #[test]
    fn test_canonical_encoding_golden_vectors_and_commitments() {
        let tx = Transaction::new("alice", 1, "bob", 500, 10);
        let tx_bytes = tx.to_canonical_bytes().unwrap();
        assert_eq!(&tx_bytes[..4], b"MTX1");
        assert_eq!(tx_bytes[4], PROTOCOL_ENCODING_VERSION);
        assert_eq!(
            hex::encode(&tx_bytes),
            "4d5458310400000005616c696365000000000000000100000003626f6200000000000001f4000000000000000a000000000000000000000000"
        );
        assert_eq!(Transaction::from_canonical_bytes(&tx_bytes).unwrap(), tx);

        let receipt = ComputeReceipt::new("t1", "alice", "w1", "c1", "m1", "p1", 100, 25, 20);
        let r_bytes = receipt.to_canonical_bytes().unwrap();
        assert_eq!(&r_bytes[..4], b"MRCP");
        assert_eq!(r_bytes[4], PROTOCOL_ENCODING_VERSION);
        assert_eq!(
            ComputeReceipt::from_canonical_bytes(&r_bytes).unwrap(),
            receipt
        );

        let tx_commit = tx.commitment_hash().unwrap();
        let r_commit = receipt.commitment_hash().unwrap();
        let block = BlockPayload::new(vec![tx], vec![receipt]);
        let block_commit = block.commitment_hash().unwrap();
        let state_commit =
            compute_state_commitment(&[(b"acc:alice", b"1000"), (b"acc:bob", b"500")]);
        let state_commit_reordered =
            compute_state_commitment(&[(b"acc:bob", b"500"), (b"acc:alice", b"1000")]);

        assert_eq!(state_commit, state_commit_reordered);
        assert_ne!(tx_commit, r_commit);
        assert_ne!(tx_commit, block_commit);
        assert_ne!(block_commit, state_commit);
    }

    #[test]
    fn test_canonical_encoding_rejects_malformed_and_trailing_bytes() {
        let tx = Transaction::new("alice", 1, "bob", 500, 10);
        let mut tx_bytes = tx.to_canonical_bytes().unwrap();
        tx_bytes.push(0xFF); // noncanonical trailing byte
        assert!(Transaction::from_canonical_bytes(&tx_bytes).is_err());

        // Truncated input
        assert!(Transaction::from_canonical_bytes(&tx_bytes[..10]).is_err());
        // Bad magic
        assert!(Transaction::from_canonical_bytes(b"BAD!01").is_err());

        let receipt = ComputeReceipt::new("t1", "alice", "w1", "c1", "m1", "p1", 10, 5, 4);
        let mut r_bytes = receipt.to_canonical_bytes().unwrap();
        r_bytes.push(0x00);
        assert!(ComputeReceipt::from_canonical_bytes(&r_bytes).is_err());

        let block = BlockPayload::new(vec![tx], vec![receipt]);
        let mut b_bytes = block.to_canonical_bytes().unwrap();
        b_bytes.push(0x42);
        assert!(BlockPayload::from_canonical_bytes(&b_bytes).is_err());
    }

    /// Blocks are bounded by bytes (8 MiB), not item count: a block of more than the old
    /// 10 000-item decoder cap must decode, or a leader could build blocks validators refuse.
    #[test]
    fn test_block_payload_decodes_more_items_than_the_old_count_cap() {
        let txs: Vec<Transaction> = (0..12_000)
            .map(|nonce| Transaction::new("alice", nonce, "bob", 1, 1))
            .collect();
        let block = BlockPayload::new(txs, Vec::new());
        let (body, witness) = block.to_body_and_witness().unwrap();
        assert_eq!(
            BlockPayload::from_data_items(&body, Some(&witness)).unwrap(),
            block
        );
    }

    /// Signatures live only in the witness, and a witness only fits the body it was made for.
    #[test]
    fn test_block_witness_is_bound_to_its_body() {
        let mut tx = Transaction::new("alice", 1, "bob", 5, 1);
        tx.signature = "11".repeat(8);
        let mut receipt = ComputeReceipt::new("t1", "c", "w", "co", "m", "p", 1, 1, 1);
        receipt.signature = "22".repeat(8);
        receipt.worker_signature = "33".repeat(8);
        let block = BlockPayload::new(vec![tx.clone()], vec![receipt]);
        let (body, witness) = block.to_body_and_witness().unwrap();
        // The body carries no signature bytes.
        assert!(!body.windows(8).any(|w| w == [0x11; 8]));

        // Another block's witness, a tampered one, or one attached twice are refused.
        let mut other_tx = tx.clone();
        other_tx.signature = "44".repeat(8);
        let (_, other) = BlockPayload::new(vec![other_tx], Vec::new())
            .to_body_and_witness()
            .unwrap();
        assert_eq!(
            BlockPayload::from_data_items(&body, Some(&other)),
            Err("witness does not match the block's witness root")
        );
        let mut decoded = BlockPayload::from_bytes(&body).unwrap();
        decoded.attach_witness(&witness).unwrap();
        assert_eq!(
            decoded.attach_witness(&witness),
            Err("block payload already has its witness")
        );
        assert!(decoded.to_witness_bytes().is_ok());
        assert!(
            BlockPayload::from_bytes(&body)
                .unwrap()
                .to_witness_bytes()
                .is_err()
        );

        // A body that smuggles a signature in an item is refused.
        let mut smuggled = BlockPayload::new(vec![tx.clone()], Vec::new());
        smuggled.detached_witness_root = Some([0; 32]);
        let mut bytes = smuggled.to_bytes();
        let item = tx.to_body_bytes().unwrap();
        let full = tx.to_canonical_bytes().unwrap();
        let at = bytes.windows(item.len()).position(|w| w == item).unwrap();
        bytes.splice(at - 4..at + item.len(), {
            let mut entry = (full.len() as u32).to_be_bytes().to_vec();
            entry.extend_from_slice(&full);
            entry
        });
        assert_eq!(
            BlockPayload::from_bytes(&bytes),
            Err("signature in a block body")
        );
    }

    /// A witness that hashes to the body's root must still be canonical and fit its items.
    #[test]
    fn test_malformed_witnesses_are_refused_even_when_the_root_matches() {
        let mut tx = Transaction::new("alice", 1, "bob", 5, 1);
        tx.signature = "11".repeat(4);
        let block = BlockPayload::new(vec![tx], Vec::new());
        let (_, good) = block.to_body_and_witness().unwrap();
        let attach = |witness: &[u8]| {
            let mut body = block.clone();
            body.detached_witness_root = Some(BlockPayload::witness_root_of(witness));
            let bytes = body.to_bytes();
            BlockPayload::from_data_items(&bytes, Some(witness))
        };
        assert!(attach(&good).is_ok());

        let mut trailing = good.clone();
        trailing.push(0);
        assert_eq!(
            attach(&trailing),
            Err("noncanonical trailing bytes in witness")
        );
        let mut magic = good.clone();
        magic[0] = b'X';
        assert_eq!(attach(&magic), Err("invalid witness canonical magic"));
        let mut version = good.clone();
        version[4] = PROTOCOL_ENCODING_VERSION + 1;
        assert_eq!(
            attach(&version),
            Err("unsupported witness encoding version")
        );
        let mut count = good.clone();
        count[5..9].copy_from_slice(&2u32.to_be_bytes());
        assert_eq!(
            attach(&count),
            Err("witness count does not match the block's items")
        );
        let mut short = good;
        short.pop();
        assert!(attach(&short).is_err());
    }

    #[test]
    fn test_block_payload_refuses_counts_its_length_cannot_hold() {
        let mut bytes = BlockPayload::default().to_canonical_bytes().unwrap();
        // Transaction count field: after magic, version, state root, witness root and timestamp.
        let count_at = 4 + 1 + 32 + 32 + 8;
        bytes[count_at..count_at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        assert_eq!(
            BlockPayload::from_canonical_bytes(&bytes),
            Err("block transaction count exceeds payload length")
        );
    }

    #[test]
    fn test_canonical_encoding_rejects_unsupported_version() {
        let mut tx = Transaction::new("alice", 1, "bob", 500, 10);
        tx.version = PROTOCOL_ENCODING_VERSION - 1;
        assert!(tx.to_canonical_bytes().is_err());
        assert!(tx.verify_signature(NET, None).is_err());

        let mut valid_tx_bytes = Transaction::new("alice", 1, "bob", 500, 10)
            .to_canonical_bytes()
            .unwrap();
        valid_tx_bytes[4] = 99; // tamper version byte
        assert!(Transaction::from_canonical_bytes(&valid_tx_bytes).is_err());

        let mut receipt = ComputeReceipt::new("t1", "alice", "w1", "c1", "m1", "p1", 10, 5, 4);
        receipt.version = 0;
        assert!(receipt.to_canonical_bytes().is_err());
        let coordinator = key(17);
        receipt.coordinator = coordinator.address();
        assert!(
            receipt
                .verify_signature(NET, coordinator.public_key())
                .is_err()
        );

        let block = BlockPayload {
            version: PROTOCOL_ENCODING_VERSION + 1,
            ..Default::default()
        };
        assert!(block.to_canonical_bytes().is_err());
    }

    fn hex_key(seed: u8) -> String {
        key(seed).public_key().to_hex()
    }

    #[test]
    fn test_stored_protocol_params_absent_are_defaults_unreadable_are_refused() {
        assert_eq!(
            ProtocolParams::from_stored(None),
            Ok(ProtocolParams::default())
        );
        let params = ProtocolParams {
            price_per_token: 7,
            ..ProtocolParams::default()
        };
        let bytes = params.to_bytes().unwrap();
        assert_eq!(ProtocolParams::from_stored(Some(&bytes)), Ok(params));
        let error = ProtocolParams::from_stored(Some(b"{not json")).unwrap_err();
        assert!(error.contains("unreadable"), "{error}");
        // A wrongly typed field must not turn into defaults either.
        assert!(ProtocolParams::from_stored(Some(br#"{"price_per_token":"x"}"#)).is_err());
    }

    #[test]
    fn test_protocol_params_validation() {
        let good = ProtocolParams {
            coordinators: vec![hex_key(1)],
            governance: vec![hex_key(2)],
            ..ProtocolParams::default()
        };
        assert!(good.validate().is_ok());
        let bad = [
            ProtocolParams {
                price_per_token: 0,
                ..good.clone()
            },
            ProtocolParams {
                epoch_reward_budget: 0,
                ..good.clone()
            },
            ProtocolParams {
                consensus_epoch_length: 0,
                ..good.clone()
            },
            ProtocolParams {
                consensus_epoch_length: MAX_CONSENSUS_EPOCH_LENGTH + 1,
                ..good.clone()
            },
            ProtocolParams {
                close_records_per_block: 0,
                ..good.clone()
            },
            ProtocolParams {
                close_records_per_block: MAX_CLOSE_RECORDS_PER_BLOCK + 1,
                ..good.clone()
            },
            ProtocolParams {
                epoch_reward_budget: MAX_EPOCH_REWARD_BUDGET + 1,
                ..good.clone()
            },
            ProtocolParams {
                coordinators: vec!["zz".into()],
                ..good.clone()
            },
            ProtocolParams {
                coordinators: vec![hex_key(1), hex_key(1)],
                ..good.clone()
            },
            ProtocolParams {
                governance: vec![hex_key(1)],
                ..good.clone()
            },
            // Keys are lowercase hex (one key, one spelling) ...
            ProtocolParams {
                coordinators: vec![hex_key(1).to_uppercase()],
                ..good.clone()
            },
            // ... and hybrid: a bare Ed25519 key is not accepted.
            ProtocolParams {
                coordinators: vec![hex::encode(
                    ed25519_dalek::SigningKey::from_bytes(&[1; 32])
                        .verifying_key()
                        .to_bytes(),
                )],
                ..good.clone()
            },
        ];
        for params in bad {
            assert!(params.validate().is_err(), "accepted {params:?}");
        }
    }

    #[test]
    fn test_coordinator_and_worker_signatures_are_not_interchangeable() {
        let key = key(5);
        let mut receipt = ComputeReceipt::new("t", "c", "w", "co", "m", "p", 1, 1, 1);
        receipt.sign_with(&key, NET);
        // The coordinator signature, copied into the worker slot, is not a worker signature.
        receipt.worker_signature = receipt.signature.clone();
        assert!(
            receipt
                .verify_worker_signature(key.public_key(), NET)
                .is_err()
        );
        receipt.sign_as_worker(&key, NET);
        assert!(
            receipt
                .verify_worker_signature(key.public_key(), NET)
                .is_ok()
        );
        assert_ne!(receipt.worker_signature, receipt.signature);
        // And the worker signature does not pass as the coordinator's.
        let mut swapped = receipt.clone();
        swapped.signature = receipt.worker_signature.clone();
        assert!(swapped.verify_signature(NET, key.public_key()).is_err());
    }

    /// A receipt is the coordinator's only for the key whose address it names, and a signed
    /// receipt round-trips through the canonical encoding.
    #[test]
    fn test_receipt_names_its_coordinator_by_address() {
        let coordinator = key(6);
        let mut receipt = ComputeReceipt::new("t", "c", "w", "co", "m", "p", 1, 1, 1);
        receipt.sign_with(&coordinator, NET);
        assert_eq!(receipt.coordinator, coordinator.address());
        let back =
            ComputeReceipt::from_canonical_bytes(&receipt.to_canonical_bytes().unwrap()).unwrap();
        assert_eq!(back, receipt);
        assert!(back.verify_signature(NET, coordinator.public_key()).is_ok());
        // The address is signed: pointing it at another coordinator breaks the signature.
        let other = key(7);
        let mut renamed = receipt.clone();
        renamed.coordinator = other.address();
        assert!(renamed.verify_signature(NET, other.public_key()).is_err());
        assert!(
            renamed
                .verify_signature(NET, coordinator.public_key())
                .is_err()
        );
    }

    #[test]
    fn test_protocol_params_find_keys_by_address() {
        let params = ProtocolParams {
            coordinators: vec![hex_key(1)],
            governance: vec![hex_key(2)],
            ..ProtocolParams::default()
        };
        assert!(params.is_coordinator(&key(1).address()));
        assert!(!params.is_coordinator(&key(2).address()));
        assert!(params.is_governance(&key(2).address()));
        assert!(!params.is_coordinator(&key(1).address().to_uppercase()));
        assert!(
            !params.is_coordinator(&hex_key(1)),
            "a key is not an address"
        );
        assert_eq!(
            params.coordinator_key(&key(1).address()).as_ref(),
            Some(key(1).public_key())
        );
    }

    #[test]
    fn test_receipt_anchor_binds_epoch_time_and_hashes() {
        let mut receipt =
            ComputeReceipt::new("job", "client", "worker", "coord", "model", "", 4, 8, 8);
        receipt.epoch_id = 3;
        receipt.worker_pubkey = "aa".into();
        receipt.request_hash = "req".into();
        receipt.response_stream_hash = "resp".into();
        receipt.price_per_token = 2;
        receipt.timestamp_start = 10;
        receipt.timestamp_end = 12;
        receipt.seal_anchor();
        let sealed = receipt.proof_hash.clone();
        assert_eq!(sealed, receipt.anchor_hex());

        receipt.epoch_id = 4;
        assert_ne!(receipt.anchor_hex(), sealed);
        receipt.epoch_id = 3;
        receipt.response_stream_hash = "other".into();
        assert_ne!(receipt.anchor_hex(), sealed);
        receipt.response_stream_hash = "resp".into();
        receipt.timestamp_end = 13;
        assert_ne!(receipt.anchor_hex(), sealed);
        receipt.timestamp_end = 12;
        assert_eq!(receipt.anchor_hex(), sealed);
    }

    #[test]
    fn test_worker_slash_is_ten_percent_and_cannot_exceed_the_cap() {
        assert_eq!(worker_slash_amount(400, 100, 1_000), Some(50));
        assert_eq!(worker_slash_amount(30, 470, 1_000), Some(50));
        // Governance may cap below the 10% base, not above it.
        assert_eq!(worker_slash_amount(1_000, 0, 500), Some(50));
        assert_eq!(worker_slash_amount(1_000, 0, 10_000), Some(100));
        assert_eq!(worker_slash_amount(0, 0, 1_000), None);
        assert_eq!(worker_slash_amount(100, 0, 0), None);
    }

    #[test]
    fn test_short_epochs_challenge_per_receipt_and_production_windows_are_global() {
        let mut params = ProtocolParams::default();
        assert!(settlement_windows_are_global(&params));
        assert!(submit_window_open(&params, 1_000, 1_000));
        assert!(!submit_window_open(
            &params,
            1_000,
            1_000 + params.submit_window_seconds
        ));
        assert!(!challenge_window_open(&params, 1_000, 1_100, 1_100));
        assert!(challenge_window_open(
            &params,
            1_000,
            1_100,
            1_000 + params.submit_window_seconds
        ));

        params.epoch_seconds = 1;
        params.submit_window_seconds = 3_600;
        params.challenge_window_seconds = 6;
        assert!(!settlement_windows_are_global(&params));
        assert!(challenge_window_open(&params, 1_000, 1_050, 1_055));
        assert!(!challenge_window_open(&params, 1_000, 1_050, 1_056));
        assert_eq!(receipt_finalize_deadline(&params, 1_000, 1_050), 1_056);
    }

    #[test]
    fn test_only_a_proven_challenge_is_upheld() {
        let escrow = JobEscrow {
            client: "client".into(),
            amount: 10,
            max_tokens: 5,
            model_id: "model".into(),
            request_hash: "req".into(),
            assigned_worker: "worker".into(),
            status: EscrowStatus::Reserved,
            epoch_id: 0,
        };
        let job = PendingJob {
            task_id: "job".into(),
            client: escrow.client.clone(),
            worker_id: escrow.assigned_worker.clone(),
            owner: "owner".into(),
            coordinator: "coordinator".into(),
            tokens: 5,
            cost: 10,
            model_id: escrow.model_id.clone(),
            request_hash: escrow.request_hash.clone(),
            response_stream_hash: "resp".into(),
            epoch_id: 0,
            timestamp_start: 1,
            timestamp_end: 2,
            price_per_token: 2,
            proof_hash: String::new(),
            submitted_at: 2,
            challenged: false,
        };
        // HashMismatch is not provable from the stored job: recomputing the anchor needs the
        // receipt's worker key, which the record no longer carries. Admission binds the anchor
        // to the registered key instead.
        assert!(!challenge_upheld(
            &job,
            &escrow,
            &ChallengeReason::HashMismatch,
            false
        ));
        assert!(!challenge_upheld(
            &job,
            &escrow,
            &ChallengeReason::CoordinatorRetract,
            false
        ));
        assert!(challenge_upheld(
            &job,
            &escrow,
            &ChallengeReason::CoordinatorRetract,
            true
        ));
    }
}
