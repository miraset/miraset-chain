# Proposal: Crypto-agile signatures and a hybrid post-quantum scheme (Ed25519 + ML-DSA-65)

**Status**: Approved and implemented, 2026-12-06 (§15). The protocol decisions are vault
ADR-0018 (hybrid signatures, validators before production, SHA-256), ADR-0019 (per-byte fee,
witness split, 7-day retention) and ADR-0020 (certificate signature retention), all Accepted.
Every engineering item of this proposal is implemented (§10–§14); what remains before
production is listed in §15.3 (fee values, the 8.5.3 re-measurement, the first green CI run,
`RotateKey`, independent review). Not a numbered ADR; see `docs/adr/README.md`. If the owner
numbers it, the next free number is ADR-0005.
**Date**: 2026-12-03
**Author**: @daochild (researched with Claude)
**Scope**: the signature and key formats of miraset-chain (transactions, receipts, protocol
keys, HotStuff votes and QCs, transport attestation, key files, remote signer). Transport key
exchange is treated separately in P7.
**Relation to protocol ADRs**: vault `protocol/decisions/0008-crypto-suite.md` (Accepted
2026-06-20) fixes the suite as Ed25519 + BLS12-381 + Blake3. Phase 2 of this proposal (P4–P6)
**changes that suite** and needs a protocol ADR in the vault that amends 0008. Phase 1 (P1–P3)
keeps Ed25519 as the only algorithm and changes only engineering formats, so this proposal can
approve it on its own.
**Research**: `docs/architecture-research/post-quantum-migration.md` (library survey,
measurements, sizes, sources). This record does not repeat those figures; it cites them as §R.n.
**Depends on**: `lib/hotstuff_rs` vendored patches (a new `MIRASET_PATCHES.md` entry for P3);
the key custody proposal (D1 `SignRequest`, D4 key files); the network binding proposal
(signatures bind the network id); the 8.5.3 measurement campaign (P6 re-measures).

## 1. Problem

1. **Every signature in the chain can be forged with a quantum computer.** Ed25519 signs
   transactions, compute receipts, governance and coordinator keys, HotStuff votes, QCs and
   timeout votes, and the transport attestation (§R.2). A forged QC breaks safety. A forged
   governance signature takes over the protocol.
2. **Every account's key is public from day one.** Before 2026-12-05 an account *was* its
   Ed25519 public key (`sender` = `pubkey`; now an address, §10). Chains that use a hash of the key as the
   address hide the key until it is first used; this chain does not. If a cryptographically
   relevant quantum computer (CRQC) appears, every account is exposed at the same time.
3. **The formats fix the algorithm in place.** `SignatureBytes([u8; 64])`
   (`lib/hotstuff_rs/src/types/data_types.rs:167`), `ed25519_dalek::VerifyingKey` as validator
   identity (261 references in 40 files), 32-byte hex checks in `ProtocolParams`
   (`src/core/types.rs:843-847`), a 104-byte attestation under a 1 024-byte handshake limit
   (`src/network/noise.rs:41-44`), and 32-byte key files (`src/keys.rs`). Any algorithm change
   today means changing every one of these at once and running a hard fork.
4. **Timing.** NIST's draft IR 8547 proposes deprecating quantum-vulnerable signatures after
   2030 and disallowing them after 2035. Formats are cheap to change before genesis and
   expensive after (a hard fork plus migrating every account, §R.6.3).

## 2. Verified facts this proposal relies on

| Fact | Evidence |
|---|---|
| ML-DSA (FIPS 204) is final. FN-DSA (FIPS 206) is still a draft. SLH-DSA (FIPS 205) is final but its signatures are 8–17 KB. | §R.3.1 |
| ML-DSA-65 sizes: public key 1 952 B, signature 3 309 B. The 32-byte seed (FIPS 204 ξ) is enough to rebuild the key pair. | §R.3.1; scratch benchmark §R.4 |
| On a laptop i7-10870H, verifying an ML-DSA-65 signature takes 65 µs with `libcrux-ml-dsa` 0.0.12 and 104 µs with `ml-dsa` 0.1.2, against 29 µs for Ed25519. Signing takes 220 µs and 797 µs, against 18 µs. | §R.4 |
| `ml-dsa` (RustCrypto) 0.1.2 has never been independently audited. `libcrux-ml-dsa` is formally verified (hax/F*) but is still at 0.0.x. | §R.3.2 |
| Both crates had 2026 advisories where verification disagreed with FIPS 204. One (RUSTSEC-2026-0125) affected only the AVX2 code path. | §R.3.2–3.3 |
| There is no post-quantum aggregate signature that is ready for production. QC size grows linearly with the quorum. | §R.5 (F) |
| The mempool verifies each item once (`src/mempool/signature_cache.rs`). | code |

## 3. Decision (proposed)

### Phase 1 — crypto-agility, Ed25519 only (pre-genesis requirement)

**P1. Tagged keys and signatures.** Every public key and signature on the wire, in blocks and
in storage carries an algorithm tag:

```rust
#[repr(u8)]
pub enum SigAlg { Ed25519 = 1, Ed25519MlDsa65 = 2 /* reserved: MlDsa65 = 3, MlDsa44 = 4 */ }
pub struct PublicKey { alg: SigAlg, bytes: Vec<u8> }   // length fixed per alg, checked on decode
pub struct Signature { alg: SigAlg, bytes: Vec<u8> }   // before any allocation beyond the bound
```

- Unknown tags are rejected. A wrong length for a tag is rejected before the buffer is
  allocated (as in `noise.rs` today).
- Signing bytes bind the algorithm: the domain becomes `domain ‖ network_id ‖ alg ‖ payload`.
  This prevents an attacker from presenting a signature made under one scheme as a signature
  under another (no cross-scheme reuse).
- A `SignatureScheme` trait in `src/crypto/` (and a mirror of it in `hotstuff_rs`) is the only
  code that calls a cryptography crate. `ed25519_dalek` imports outside it are removed.
- Canonical encoding in blocks and state is binary. Hex is allowed at the RPC and JSON edge
  only.

**P2. The address is a hash of the key, not the key.**

- `address = SHA-256("MIRASET:ADDR:v1" ‖ alg ‖ pubkey)`, 32 bytes. `sender` and `recipient`
  become addresses.
- The state stores `address → (alg, pubkey)`. The first transaction from an address carries
  the full public key. Later transactions carry only the signature. Verification looks the key
  up in state.
- `RotateKey { new_alg, new_pubkey }` changes the key bound to an address. It must be signed by
  the current key, and by the new key as proof of possession.
- The MSR-C `msrc1…` Bech32m encoding (ADR-0008 consequences) wraps the 32-byte address, so it
  survives key rotation and algorithm changes.

**P3. HotStuff identity and signatures in `hotstuff_rs`** (new vendored patch).

- `ValidatorSet` is keyed by `ValidatorId = H(PublicKey)`. The full `PublicKey` is stored once
  per validator-set version.
- `SignatureSet` holds tagged signatures and replaces `Vec<Option<[u8; 64]>>`.
- `SignRequest` and the `ValidatorSigner` trait (custody D1) carry `SigAlg`. A signer refuses
  any algorithm it was not configured for.
- Message-size bounds become constants derived from the largest enabled tag. Affected: votes,
  QCs, block-sync responses, `PROGRESS_MSG_BUFFER_BYTES`, and `MAX_HANDSHAKE_MESSAGE` (P5).

After Phase 1 the chain still uses only Ed25519. It produces the same signatures as before; only
their framing changes. Phase 1 is the part that has to land before genesis.

### Phase 2 — hybrid post-quantum signatures (needs a protocol ADR amending 0008)

**P4. The scheme is `Ed25519MlDsa65`, a hybrid.**

- A signature is `ed25519_sig (64) ‖ mldsa65_sig (3 309)`. A public key is
  `ed25519_pk (32) ‖ mldsa65_pk (1 952)`.
- Verification accepts only if **both** components verify over the same tagged signing bytes. A
  bug in the young ML-DSA code then cannot forge on its own, and a quantum attacker who breaks
  Ed25519 cannot forge on their own either.
- Both secrets are derived from one 32-byte master seed with HKDF-SHA-256, using the labels
  `"MIRASET:KEY:ed25519:v1"` and `"MIRASET:KEY:mldsa65:v1"`. The custody rules stay the same: a
  key file is still a 32-byte secret, mode 0600, `create_new`, and zeroized after use. Only an
  algorithm tag is added to the file.
- ML-DSA signs in hedged (randomized) mode. The signing context string is the domain from P1.

**P5. Where Phase 2 applies, in order.**

1. Validator keys: votes, timeout votes, block advertisement, QC.
2. Transport attestation: `MAX_HANDSHAKE_MESSAGE` goes to 8 KiB. That is still a small bound
   before authentication.
3. Governance and coordinator keys in `ProtocolParams`.
4. Compute receipts: coordinator and worker.
5. Accounts: new accounts may use `Ed25519MlDsa65`. Existing Ed25519 accounts move with
   `RotateKey`. The cutoff after which Ed25519-only authorization is refused is an owner decision
   (§8 Q6). *Superseded by §9 (2026-12-05): hybrid only, no plain Ed25519 accounts, `RotateKey`
   deferred.*

**P6. Library and verification discipline.**

- Primary implementation: `libcrux-ml-dsa` (formally verified, fastest), with its version pinned
  exactly.
- CI differential oracle: RustCrypto `ml-dsa`. Every NIST ACVP vector, every Wycheproof vector
  and a fuzzing corpus must give the same accept/reject result in both crates. The build fails
  if they differ.
- Every validator uses the same backend for verification in consensus. If the primary crate
  dispatches on CPU features (AVX2 or NEON), consensus verification uses the portable path, or
  CI proves that the portable and SIMD paths agree on the vectors above (to be checked against
  the crate's features before implementation).
- `cargo audit` gates CI. A RustSec advisory against either ML-DSA crate blocks releases until
  it has been triaged.
- Fees are charged per byte of signature, so larger post-quantum transactions pay for the
  storage they use.

**P7. Transport key exchange: deferred, low priority.** Consensus traffic becomes public in
blocks, so recording it now to decrypt later gains an attacker little. Authentication (P5.2) is
what matters. When it is needed, the options are a PQNoise hybrid XX (`clatter`) or a
`libcrux-psq` pre-shared key mixed into the existing `snow` handshake. For RPC behind TLS,
rustls's hybrid `X25519MLKEM768` group is the option. A separate proposal decides this.

## 4. Consequences

### Positive

- An algorithm change becomes a configuration and protocol-version change, not a format
  rewrite.
- A future quantum computer cannot forge QCs, governance actions, or the transactions of
  accounts that have migrated.
- Addresses are a fixed 32 bytes whatever the algorithm, and stay stable across key rotation.
- Key rotation exists, which also closes custody threat K5 for accounts.

### Negative

- Size. Each stored item grows from about 750 B to about 4.45 KB with the hybrid scheme and
  key registration (about 6×; a receipt carries two signatures). At the measured capacity,
  disk use goes from 145 GB/day to about 850 GB/day per validator. An idle chain (1 block/s,
  n = 5) goes from 130 MB/day to about 1.3 GB/day, because every block stores its QC.
  Committed blocks are never deleted today, so this is permanent growth until a pruning
  decision is made. A QC grows from 256 B to 13.2 KB at n = 5, and to about 222 KB at
  n = 100 (§R.4). This makes the pruning and retention decision (performance finding 16) more
  urgent.
- CPU. Verification costs about 0.14–0.23 core at 2 200 items/s, and signing a vote takes
  0.2–0.8 ms. Both are acceptable (§R.4).
- Two signature stacks to maintain, plus a differential oracle crate in CI.
- The BLS12-381 aggregation path in ADR-0008 (OD-21, R-A20) has no post-quantum successor. If it
  is built, it will have to be replaced.
- Wallets, workers, the coordinator and RPC clients must handle tagged formats and addresses.

### Risks and mitigations

| Risk | Mitigation |
|---|---|
| A verification bug in an ML-DSA crate makes validators disagree (fork or halt) | Hybrid AND-verification (P4); differential CI and one uniform backend (P6); pinned versions |
| Too few vectors for the hybrid construction itself | Its own test vectors are generated from both component vector sets and kept in the repo |
| The format change slips past genesis | P1–P3 are a release gate before genesis (§8 Q2) |
| HSM and KMS support for ML-DSA is narrow | The signer abstraction (custody D1) isolates it. AWS KMS has supported ML-DSA since 2025-06. A local-file signer remains the default. |
| Changing `hotstuff_rs` types widely | One patch, recorded in `MIRASET_PATCHES.md`, with the upstream test suite kept green |

## 5. Alternatives considered

| Alternative | Why not (now) |
|---|---|
| Do nothing until a CRQC is imminent | The formats would freeze at genesis. Migrating after launch means a hard fork plus moving every account, and the account keys are already public. |
| Pure ML-DSA-65, no hybrid | Puts all safety on ML-DSA crates at 0.0.x/0.1.x with recent verification advisories. Can follow later as tag 3 once the libraries mature. |
| ML-DSA-44 everywhere | NIST category 2. 27 % smaller signatures and faster signing. Suitable for validator vote keys that rotate often, but weaker for long-lived accounts (§8 Q3). |
| FN-DSA (Falcon) | Signatures about 5× smaller than ML-DSA-65, but FIPS 206 is not final and constant-time signing is hard. Revisit once it is final, as a new tag. |
| SLH-DSA | 8–17 KB signatures and slow signing. Possible later for a genesis or governance root key only. |
| BLS12-381 aggregation (ADR-0008) | Not post-quantum. |
| RustCrypto `ml-dsa` 0.1.2 as the primary implementation | No `unsafe`, no CPU-specific code paths, standard `signature` 3 traits, Wycheproof in its own tests. But it has never been independently audited, and signing averages about 1 ms against about 155 µs for libcrux (§R.4). Owner kept `libcrux-ml-dsa` as primary on 2026-12-03 (§9); `ml-dsa` stays the CI oracle. |
| `aws-lc-rs` as the primary implementation | Strongest FIPS story, but it is a C toolchain dependency, and ML-DSA stability in 1.19 is unconfirmed. Choose it if FIPS 140-3 becomes a requirement (§8 Q5). |

## 6. Rollout slices (each with a review agent before commit and `scripts/lint.sh` green)

| Slice | Content | Phase | Estimate |
|---|---|---|---|
| S1 | `SigAlg`, `PublicKey`, `Signature`, `SignatureScheme`; tagged binary encoding in `src/core`, RPC edge, genesis, `ProtocolParams` | 1 | 2–3 wk |
| S2 | `hotstuff_rs` patch: `ValidatorId`, tagged `SignatureSet`, `SignRequest` with alg, derived size bounds | 1 | 2–3 wk |
| S3 | Hash addresses, key registration in state, `RotateKey`, per-byte signature fees | 1 | 1.5–2 wk |
| S4 | `Ed25519MlDsa65` scheme, HKDF seed split, ACVP, Wycheproof and differential CI | 2 | 1–1.5 wk |
| S5 | Validators, transport attestation, `ProtocolParams` keys and receipts on the hybrid scheme; key files and remote signer with alg tag | 2 | 1 wk |
| S6 | Re-run 8.5.3 measurements (throughput, disk, bandwidth at n = 5 and a simulated larger n) | 2 | 1 wk |

Total ≈ 8.5–11.5 engineer-weeks (§R.7). Phase 1 alone ≈ 5.5–8 weeks.

## 7. Tests (when approved)

- Decoding: unknown tag, wrong length per tag, truncated data and oversized data are all
  rejected before allocation. Round-trip property tests for every tag.
- Cross-scheme: an Ed25519 signature presented under the hybrid tag fails, and the reverse
  fails. Changing the alg byte in the signing bytes fails.
- Hybrid: a valid Ed25519 part with a corrupted ML-DSA part fails, and the reverse fails.
- Differential: ACVP, Wycheproof and fuzzed inputs give identical results in `libcrux-ml-dsa`
  and `ml-dsa`.
- Addresses: the first transaction must carry the key, and later ones must not. `RotateKey`
  requires both signatures. After rotation, a replay with the old key is refused.
- Consensus: a 5-validator devnet with hybrid keys commits, and a QC with one corrupted ML-DSA
  component is rejected by every replica. Restart and recovery work with tagged
  `SignatureSet`s in storage.
- Transport: a hybrid attestation passes under the new `MAX_HANDSHAKE_MESSAGE`, and an
  oversized one is refused unread.

## 8. Decisions for the owner

1. **Q1.** Accept Phase 1 (P1–P3) as an engineering decision now, independent of the vault?
   *Recommended: yes.*
2. **Q2.** Make Phase 1 a release gate before genesis? *Recommended: yes.*
3. **Q3.** Hybrid parameter set: ML-DSA-65 everywhere (recommended), or ML-DSA-44 for validator
   vote keys?
4. **Q4.** Raise a vault protocol ADR amending 0008 for Phase 2, and pause the BLS12-381
   aggregation work (OD-21 / R-A20) until it is decided?
5. **Q5.** Is FIPS 140-3 validation a requirement? (If so, `aws-lc-rs` replaces `libcrux-ml-dsa`
   in P6.)
6. **Q6.** The account cutoff: a height or date after which Ed25519-only authorization is
   refused, and what happens to accounts that have not migrated (frozen, or a recovery path).
7. **Q7.** Number this record (ADR-0005) or keep it as a proposal until the register is
   recovered.
8. **Q8.** Retention: should validators prune transaction and receipt signatures, and
   intermediate QCs, from blocks older than a finalized checkpoint (new nodes sync from a
   snapshot), leaving full history to archive nodes? Today committed blocks are kept forever.

## 9. Approval record

| Date | Decision | By |
|---|---|---|
| 2026-12-03 | P6 library: `libcrux-ml-dsa` stays the primary implementation; RustCrypto `ml-dsa` 0.1.2 was considered as primary and declined, and remains the CI differential oracle. The rest of the proposal is still Proposed. | owner (@daochild) |
| 2026-12-05 | Implement on branch `feat/pq-app-signatures`, **consensus unchanged** (HotStuff votes, QCs, validator keys and the transport attestation stay Ed25519; P3, P5.1 and P5.2 are out of scope). Scope: the whole app layer, i.e. transactions, compute receipts (coordinator and worker), and governance and coordinator keys in `ProtocolParams` (P5.3–P5.5). Hybrid only: no plain Ed25519 accounts (Q6 is moot before mainnet; devnet and testnet keys are regenerated). Public keys are registered once in state; the address is a hash of the key (P2). `RotateKey` is deferred, because with address = H(key) a rotation needs a mutable binding, which is not needed before mainnet. Parameter set ML-DSA-65 (Q3). The vault ADR amending 0008 (Q4) is still to be written. | owner (@daochild) |
| 2026-12-05 | Vault ADR-0018 (hybrid post-quantum signatures) **Accepted**, amending ADR-0008. MSR-C payload becomes `class ‖ address (32)`; no production MSR-C was issued, so no conversion table. Hash function and validator plan delegated by the owner ("the better and more quantum-resistant option"): SHA-256 stays (Blake3 gives no extra quantum margin); validators move to the same hybrid scheme **before any production use** (P1, P3, P5.1, P5.2 become a release gate) and BLS12-381 aggregation is dropped in favour of signature-set QCs. Per-byte fees and pruning (P7): deferred to the next step. | owner (@daochild); hash and validator choices delegated |

## 10. Implementation (2026-12-05, branch `feat/pq-app-signatures`)

Scope as approved in §9 (2026-12-05): the app layer only. Commits `e042992` (scheme) and
`4fff584` (app layer, encoding v2). Consensus code and `lib/hotstuff_rs` are unchanged.

**Done.**

- `src/crypto` (P4, P6; since 2026-12-05 a re-export of `hotstuff_rs::types::hybrid_signature`, vendored patch #23): tag `2` = `Ed25519MlDsa65`. A public key is
  `0x02 ‖ ed25519 (32) ‖ mldsa65 (1 952)` = 1 985 bytes and a signature
  `0x02 ‖ ed25519 (64) ‖ mldsa65 (3 309)` = 3 374 bytes. Both halves sign `0x02 ‖ message`;
  ML-DSA context `MIRASET:PQ:v1`, hedged signing. Ed25519 is verified strictly and refuses
  non-canonical and small-order keys. The HKDF-SHA-256 seed split uses the labels of P4.
  `libcrux-ml-dsa =0.0.12` is called through its portable instantiation by name, so every
  validator runs the same code. RustCrypto `ml-dsa =0.1.2` is a dev-dependency oracle: keygen
  matches, and accept/reject agrees on mutated signatures and keys. A pinned known-answer test
  fixes the address and key of seed `[1; 32]`.
- Addresses (P2): lowercase hex of `SHA-256("MIRASET:ADDR:v1" ‖ tagged public key)`. The tag is
  part of the key, so it is part of the address as P2 intended.
- Register once (P2): a transaction may carry its public key, which must hash to `sender`. The
  first applied transaction that carries it writes `pk:<address>` (raw key, write-once,
  protected from pruning). Later transactions may omit the key. Admission refuses a keyless
  transaction until the sender's key is committed. Execution requires a registered key, from
  committed state or from earlier in the block. The signature pre-pass resolves keys from
  committed state only, and a keyless transaction it cannot resolve is checked inline by
  execution instead of failing the block, so leader and validators apply one rule. Every
  account with nonce > 0 therefore has a registered key.
- Signing bytes (P1, partly): domains `MIRASET:TX:SIGN:v4`, `RECEIPT:SIGN:v4`,
  `RECEIPT:WORKER:v4`. The algorithm is bound by the tag inside each signed message rather than
  as a separate byte after the network id. The transaction's signed bytes end with its `pubkey`
  field, so a relay cannot add or strip the key without a new signature (review finding).
- Canonical encoding v2 (P1): keys and signatures are raw bytes in blocks and digests, and
  lowercase hex in JSON. Uppercase hex is refused, so a digest has one spelling.
- Receipts and `ProtocolParams` (P5.3, P5.4): genesis lists hybrid public keys. Receipts name
  the coordinator by address (inside the signed bytes), and allowances are keyed by that
  address. The worker signs with the key registered for its owner address. Genesis refuses an
  authority key whose Ed25519 half is a validator key (roles stay separate, ADR-0007).
- Key files and CLI: an account key file holds a 32-byte seed in the existing format, without an
  algorithm tag. Validator key files are unchanged. New `keygen --account` and `address`
  commands; `sign-transfer` carries the key at nonce 0 or with `--include-pubkey`. The devnet
  faucet, coordinator and governance keys are hybrid.
- Measured, release build, 16 threads: one hybrid verification ≈ 360 µs on one thread
  (ML-DSA-65 ≈ 250 µs of it); the signature pass over 20 000 transfers ≈ 1.8 s uncached and
  ≈ 0.37 s cached. A transfer carries 5 359 bytes of key and signature (3 374 without the key),
  against 96 bytes for Ed25519.

**Not done (open).**

- P1 for consensus, P3, P5.1 and P5.2: out of scope by the owner decision.
- `RotateKey`: deferred (§9).
- Per-byte signature fees (P6): done in §11.
- ACVP and Wycheproof vectors and fuzzing (P6): done 2026-12-06, see §12. Coverage-guided
  fuzzing (`cargo fuzz`) is not set up; the repository has no CI workflow yet, so the vectors
  run in `cargo test`.
- Re-run of the 8.5.3 measurements (S6).
- Vault protocol ADR amending 0008 (Q4): vault ADR-0018, Accepted 2026-12-05. It settles the
  MSR-C payload as `class ‖ address (32)` (ADR-0017 had `class ‖ Ed25519 key (32)`).
- Validator signatures (P1, P3, P5.1, P5.2): release gate before production use (ADR-0018 item
  5); implemented in §12.
- Per-byte signature fees and signature retention (P7): decided and implemented, §11.
- Review findings left at LOW: `ProtocolParams` re-parses its listed keys on every lookup, and
  receipt signatures are verified serially without a cache. Both fixed 2026-12-06, §14.

## 11. Fees and signature retention (owner decisions 2026-12-05)

Decisions: (1) option B, a protocol minimum fee per byte enforced by validators; (2) change
the block format now, before genesis, so signatures can be dropped later; (3) keep signatures
for a window only: "we only need proof that the transactions happened and that the sequence
of blocks is right".

- **Fee** (commit `95a6d84`): a transaction pays at least `fee_base + fee_per_byte × its
  canonical size`, key and signature included. Both are genesis `ProtocolParams` (0 until
  economics sets them). Execution, shared by block production and validation, refuses an
  underpaying transaction; admission answers 400. System calls pay it too; receipts carry no
  fee.
- **Block format v3**: a block's data is two items. The body holds every field with the
  signatures left empty, plus a witness root; the witness holds the signatures in block order
  (every transaction's, then each receipt's coordinator and worker signatures). The block's
  data hash commits to the body, and the body to the witness through the witness root
  (`SHA-256("MIRASET:WITNESS:COMMIT:v1" ‖ witness)`). Public keys stay in the body, because
  registering them is state. Live proposals must carry both items. Block sync also accepts a
  body alone and executes it without signature checks: the certificates on the block and its
  descendants vouch for it, as they vouch for its execution. It still checks that every carried
  key hashes to its sender, since registering keys is state. Only the last block a sync session
  inserts can lack a certificate; a forged one is speculative, never becomes the locked or
  highest certified block, and never commits. Since its signatures are not checked, such a
  block can carry arbitrary (still consistently executed) transitions: the cost to the victim
  is one wasted execution and a dead sibling in its block tree.
- **Retention**: a validator drops the witness of committed blocks stamped more than
  `--witness-retention-hours` (default 168, 7 days) before its committed tip and keeps
  everything else: headers and certificates (the chain of blocks) and bodies (which
  transactions happened, their keys, the state and witness roots). `node::witness_pruning`
  runs from the commit hook, at most once a second and 256 blocks per pass, oldest first; one
  write rewrites a block's data length to 1 and deletes the witness, and
  `meta:witness_pruned_height` records progress. `0` keeps every signature (archive node).
  `tests/witness_retention.rs`: pruned nodes keep committing, and a validator started later
  with an empty store syncs pruned blocks from them and reaches the same state.
- **Not done**: the fee values (economics). Certificates (QCs) were kept in full until §13.
  The fee, block format and retention decisions are
  recorded in vault ADR-0019, Accepted 2026-12-05 (with the 7-day default window).

## 12. Hybrid validator signatures (ADR-0018 item 5, 2026-12-06)

Validators sign with the hybrid scheme of §10 (`hotstuff_rs` patch #24). Design choices were
delegated to Engineering by the owner:

- **Identity.** A validator is still identified by the Ed25519 half of its hybrid key
  (`PqPublicKey::validator_id`). Leader order, peer maps, the signing guard and every map keyed
  by validator stay as they were. The validator set stores the full hybrid key next to each
  identity, and the network id hashes full keys (`MIRASET:VALIDATORS:v2`), so a genesis file
  fixes both halves.
- **What is signed.** Phase votes, timeout votes, block advertisements and transport
  attestations, as `MIRASET:VALIDATOR:v1 ‖ upstream signing bytes`, so no validator signature
  can be replayed as an account or receipt signature: no domain is a prefix of another
  (`src/consensus/signer_tests.rs`).
  QCs and timeout certificates are sets of these signatures (no aggregation; BLS12-381 is
  dropped by ADR-0018). Block advertisements get their own domain (`MIRASET:ADVERTISE-BLOCK:v1`):
  upstream signed the same bytes for an advertisement of height H and a timeout vote for view H
  (review finding).
- **Cost of forgeries.** Verification is AND, so a failed Ed25519 half rejects at once and a
  forged signature (an unauthenticated handshake, a bad vote) never costs an ML-DSA check.
- **Validator-set updates** (unused by miraset today, which has a static set): updates holding
  two keys for one identity are refused, inserts apply in key order, and a delete must name
  the stored key.
- **Where keys come from.** A signature is always checked against the hybrid key that the
  committed (or previous) validator set lists for the signer's identity, never against a key
  the sender supplies. The transport attestation carries identity, expiry and signature; the
  receiver checks it against the genesis key for that identity, so a peer that knows only an
  Ed25519 key cannot attest. Block-sync servers are checked against the committed set or its
  pending inserts.
- **Sizes.** A signature is 3 374 bytes instead of 64. The handshake message bound grows from
  1 KiB to 8 KiB. A certificate of five votes is about 17 KB; certificates were not pruned
  then (ADR-0019, open; pruned since §13).
- **Keys and CLI.** A validator key file still holds a 32-byte seed; it now derives a hybrid
  key, so `pubkey`, genesis `validators[].pubkey` and `--validator-pubkey` take the 3 970-hex
  hybrid key, and the remote signer serves it. Hybrid ML-DSA signing is hedged, so re-signing
  a message gives a different signature; nothing relies on signature equality.
- **Breaking.** Genesis format, network ids, the consensus and transport wire formats and the
  storage schema (v3) change: recreate devnets and regenerate testnet genesis files.
- **Known limits.** Transport trusts genesis keys only, which matches the static validator set;
  a validator added by a future set update would need another key source. Certificates are
  verified signature by signature (up to N ML-DSA checks per certificate from an authenticated
  peer).

Tests: `lib/hotstuff_rs/src/types/signer_tests.rs` (domain, round trip, wrong key),
`src/network/noise_tests.rs` (attestation checked against the genesis hybrid key; a swapped
ML-DSA half and a peer missing from genesis are refused), `src/signer/client.rs` (a signature
without the validator domain is refused), and every consensus integration test, which now
runs on hybrid validator keys.

Vectors and fuzzing (`hotstuff_rs` patch #25, P6):
- The ML-DSA-65 calls pass NIST ACVP keyGen (25) and sigVer, external pure (15), plus
  Wycheproof verify (210) and sign-from-seed (88). Commits and hashes are pinned in
  `lib/hotstuff_rs/test_vectors/README.md`.
- Seeded mutation fuzzing checks:
  - key and signature decoding;
  - Borsh decoding of the consensus types that carry them;
  - verification, including a key that keeps a validator's Ed25519 half with a changed
    ML-DSA half;
  - the Noise attestation payload (`src/network/noise_tests.rs`).
- Not covered:
  - external-μ signing cases;
  - HashML-DSA;
  - coverage-guided `cargo fuzz` (needs nightly and a CI job): set up 2026-12-06, §14.

Not done: re-measuring throughput and storage (8.5.3) with hybrid validators. Certificate
pruning: §13.

## 13. Certificate signature retention (vault ADR-0020, 2026-12-06)

A 5-validator certificate is about 17 KB, every block carries its parent's, and the block hash
covered it whole, so certificates could not be pruned. The owner chose to split them like the
witness; vault ADR-0020 (Accepted 2026-12-06) records the design, `hotstuff_rs` patch #26
implements it:
- **Hash.** `Block::hash` covers the certificate body (chain id, view, block, phase) and
  `SHA-256("MIRASET:QC-SIGS:v1" ‖ signatures)`. `SignatureSet` holds the signatures or only
  that root. A pruned certificate never verifies and never becomes the highest or locked PC;
  it still drives commits. Known-answer test in `certificate_pruning_tests.rs`.
- **Pruning.** The retention pass of §11 (`node::witness_pruning`, same window and progress
  key) also replaces each old committed block's certificate signatures with their root
  (`hotstuff_rs::block_tree::pruning`). Kept: checkpoints (blocks at `h % 256 == 1`, the
  certificate of every 256th block) and the genesis PC.
- **Sync.** A response whose last block is pruned carries a proof: headers of the next blocks
  up to the first with a kept certificate (at most 256). The client walks blocks and proof
  from the top: a full certificate above a pruned block is verified (at most
  `blocks / 256 + 4` per response),
  and a block with a correct hash that is certified certifies its parent. A pruned block is
  accepted only if its recomputed hash is certified. A pruned block without a proof ends the
  session without the hard blacklist; a failing proof blacklists.
- **Storage.** Past the window a block keeps a 33-byte set (tag and root) instead of the
  signatures; checkpoints add about 66 bytes per block for 5 validators.
- **Limits.** Proofs are verified against the client's validator sets, as any synced
  certificate; miraset does not change its set (vault ADR-0016). An archive node
  (`--witness-retention-hours 0`) keeps every certificate.
- **Breaking.** Block hash, certificate and sync response encodings; storage schema v4.

Tests: `lib/hotstuff_rs/src/block_sync/certificate_proof_tests.rs` (proofs, forged and
substituted blocks, a block claiming a certified hash, the verification cap, server proof and
pruning helper), `certificate_pruning_update_tests.rs` (commits without locking),
`src/node/witness_pruning.rs` and `tests/witness_retention.rs` (a validator started later syncs
blocks with pruned certificates through proofs and reaches the same state).

## 14. Verification tooling and the review findings (2026-12-06)

The owner asked for the remaining engineering recommendations to be implemented; tests are run
by the owner. No consensus rule, encoding or storage format changes in this step.

- **Coverage-guided fuzzing (P6).** Two `cargo fuzz` crates, each its own workspace so the
  node build and `scripts/lint.sh` never pull in libFuzzer:
  - `lib/hotstuff_rs/fuzz` (patch #27): `pq_decode` (key and signature decoding: canonical
    length and tag only, lowercase hex only, round trip), `pq_verify` (against one fixed key,
    message and signature, any other message, signature or key must be refused: a pass is a
    forgery or a second encoding of one signature) and `consensus_message` (Borsh decoding of
    every peer message, block and block header never panics).
  - `fuzz/`: `canonical_transaction` and `canonical_receipt` (whatever decodes re-encodes to
    the same bytes, so one item has one digest) and `block_payload` (body and witness: the
    target writes the witness's root into the body so the fuzzer gets past the hash check;
    decoded payloads re-encode to the same body and witness, a body alone to the same body).
- **Hybrid known-answer vectors** (risk table, §4). `lib/hotstuff_rs/test_vectors/
  hybrid_ed25519_mldsa65.txt`: 5 vectors (seed, message, key, address, signature) that fix the
  HKDF seed split, the tagged encodings, the address and the `0x02 ‖ message` binding with the
  ML-DSA context. The test also checks each half with the component library directly, and that
  neither half alone nor the untagged message verifies. They are the reference for wallets and
  SDKs that implement the scheme.
- **CI** (`.github/workflows/ci.yml`; the repository had none). Jobs: `lint` (`scripts/lint.sh`,
  plus rustfmt and clippy for the fuzz crates), `test` (the `hotstuff_rs` suite with the ACVP,
  Wycheproof and differential tests, then `cargo test --all-targets`), `audit` (`cargo audit
  --deny warnings` over all four lock files, so a RustSec advisory against `libcrux-ml-dsa`,
  `ml-dsa` or any other dependency fails the build, as P6 requires) and `fuzz` (nightly, every
  target 60 s per push and pull request, 10 min on the nightly schedule, corpus cached, crash
  artifacts uploaded). The nightly schedule re-runs the audit, because advisories arrive
  without commits.
- **`ProtocolParams` keys** (review finding, LOW). Coordinator and governance lookups no longer
  decode and hash every listed key per call: parsed keys and their addresses are memoized per
  process by their hex string (at most 64 entries; parsing is a pure function of the string, so
  a cached answer is the parse result).
- **Receipt signatures** (review finding, LOW). A receipt's two hybrid signatures were verified
  at admission and again in each block execution on the node. They now share the node's
  verified-signature cache (`mempool::SignatureCache::verify_receipt`), keyed by
  `ComputeReceipt::verified_digest`: SHA-256 of `MIRASET:RECEIPT:VERIFIED:v1`, the network id,
  the coordinator and worker keys checked against, and the canonical receipt with both
  signatures. Every input of both checks is in the key, so a hit only stands for a check that
  would pass; block validity does not change. Admission records a receipt once it is pooled;
  execution (leader and validators) consults and fills the cache. Verification now runs after
  the cheap state checks of `apply_receipt`; every failure still refuses the receipt before
  anything changes, so the order does not change which receipts apply.

**First CI run (2026-12-06).** The audit found `curve25519-dalek` 4.1.3 (RUSTSEC-2026-0620:
the AVX-512 backend, which 4.x selects on nightly builds on AVX-512 CPUs, can compute a wrong
scalar multiplication; for Ed25519 a valid signature could look invalid, so nodes could
disagree), `snow` 0.10.0 (RUSTSEC-2026-0626), `rand` 0.7.3 in `hotstuff_rs` (unsound), a yanked
`pin-project-lite` and the unmaintained `proc-macro-error2`. Fixed by `ed25519-dalek` 3 with
`curve25519-dalek` 5.1.0 (patch #28; no source change, identical keys and signatures per the
known-answer tests), `snow` 0.10.3, `rand` 0.8.6 and a lock update. `proc-macro-error2` has no
fix; it is a build-time proc-macro of `libcrux-ml-dsa`'s dependencies, so `.cargo/audit.toml`
ignores that one advisory with its reason. The lint job failed on a newer stable that deprecated
`fetch_update`; `rust-toolchain.toml` now pins 1.100.1 for local builds and CI alike.

Tests added: `src/mempool/signature_cache.rs` (a receipt is verified once per key pair; swapped
keys, another network or a changed field are checked again and fail),
`lib/hotstuff_rs/src/types/hybrid_signature_kat_tests.rs`. Lint: OK. Long suites and the fuzz
targets were not run in this step.

## 15. Completion of the transition

### 15.1 Where each part of the decision ended

| Item | Outcome | Where |
|---|---|---|
| P1 tagged keys and signatures | Implemented for one tag, `2` = Ed25519 + ML-DSA-65. Unknown tags and wrong lengths are refused before copying. The algorithm is bound by the tag inside the signed message (`tag ‖ message`), not by a separate byte after the network id. Tags `1` (Ed25519 alone), `3` (ML-DSA-65 alone) and `4` (ML-DSA-44) stay reserved and are refused. | §10, patch #23 |
| P2 hash addresses, register once | Implemented. `RotateKey` deferred (§9); design in §15.4. | §10 |
| P3 HotStuff identity and signatures | Implemented with one deviation: a validator is identified by the Ed25519 half of its hybrid key, not by `H(PublicKey)`, so maps, leader order and messages kept their type. Signatures are always checked against the full hybrid key from the validator set. QCs are signature sets. | §12, patch #24 |
| P4 hybrid scheme | Implemented: AND verification, HKDF seed split, hedged ML-DSA, context `MIRASET:PQ:v1`. | §10 |
| P5.1 validators, P5.2 transport attestation | Implemented (release gate of ADR-0018 item 5). | §12 |
| P5.3–P5.5 governance, coordinators, receipts, accounts | Implemented, hybrid only. | §10 |
| P6 library discipline | `libcrux-ml-dsa =0.0.12`, portable path called by name on every node; RustCrypto `ml-dsa =0.1.2` as differential oracle; ACVP, Wycheproof and hybrid KAT vectors; seeded mutation and coverage-guided fuzzing; `cargo audit` gate in CI. Per-byte fee: mechanism implemented, values pending (§15.3). | §10, §11, §12, §14 |
| P7 transport key exchange | Deferred to a separate proposal (§15.5). | — |
| Storage growth (§4) | Witness and certificate signatures are dropped past the 7-day window; checkpoints every 256 blocks; archive nodes keep everything. | §11, §13 |

Owner questions of §8: Q1 superseded (the owner went to the hybrid scheme directly, so Phase 1
did not ship as Ed25519-only); Q2 yes, as ADR-0018's release gate; Q3 ML-DSA-65; Q4 vault
ADR-0018, BLS12-381 dropped; Q5 not raised, so `libcrux-ml-dsa` stays (if FIPS 140-3 becomes a
requirement, `aws-lc-rs` replaces it behind the same module); Q6 moot before mainnet; Q7 still
unnumbered; Q8 vault ADR-0019 and ADR-0020.

### 15.2 Security after the transition

- **A quantum attacker** who can solve discrete logarithms recovers every Ed25519 secret from
  its public key. That forges nothing: every signature also needs its ML-DSA-65 half (AND
  verification). Account keys, validator keys, governance and coordinator keys and receipts are
  all hybrid, so no Ed25519-only authorization remains anywhere in the chain, and no emergency
  migration is needed when such a computer appears.
- **A break or bug in ML-DSA-65** (or in `libcrux-ml-dsa`) falls back to Ed25519: secure against
  classical attackers, not against quantum ones. The response is §15.4 (a new tag and key
  rotation), not a hotfix of the verifier on a running chain.
- **Divergence between nodes** (one accepts a signature another refuses) is the consensus risk
  specific to young PQ code. Mitigations in place: one pinned version, one portable code path,
  the differential oracle, independent vectors and fuzzing in CI.
- **Residual, transport.** The Noise handshake still uses X25519. A quantum attacker could
  recover a validator's static X25519 secret from its public static key, replay its (public)
  hybrid attestation and pose as it at the transport level. That gives eclipse or
  denial-of-service, not forgery: every consensus message carries its own hybrid signature.
  Recorded traffic becomes readable, but it is mostly published in blocks anyway. P7 closes
  this.
- **Residual, history.** Past the retention window old signatures are gone; blocks are tied to
  certificates through hash roots and checkpoints (§13). A node syncing from scratch trusts the
  validator set it holds, as for any certificate.

### 15.3 Release gate before production

| # | Item | State | Owner |
|---|---|---|---|
| 1 | App layer, validators and transport attestation on the hybrid scheme | done (§10, §12) | — |
| 2 | Per-byte fee mechanism; witness and certificate retention | done (§11, §13) | — |
| 3 | Vectors, differential tests, fuzz targets, CI workflow with audit | done (§12, §14) | — |
| 4 | First green run of `.github/workflows/ci.yml` on GitHub, including `audit` and `fuzz`; CI required for merges | open | owner (repository settings) |
| 5 | `fee_base` and `fee_per_byte` values in the production genesis | open | economics (vault) |
| 6 | 8.5.3 re-measurement with hybrid validators and pruning (throughput, disk per day, bandwidth, n = 5 and a simulated larger n), S6 | open, deferred by the owner | engineering |
| 7 | `RotateKey` (§15.4) | design proposed, needs owner approval | owner, then engineering |
| 8 | Independent review of the hybrid module and patches #23–#27 (part of the TODO 8.5.2 consensus review scope) | open | owner |
| 9 | Regenerated genesis and keys for every network (formats changed in §10–§13) | per network, at launch | operators |

### 15.4 Key rotation and future algorithm changes (proposed, not implemented)

An address is the hash of the key it was created with, and the chain holds one key per address.
Without rotation, moving an account to another algorithm, or away from a compromised key, means
moving its funds to a new address. That is acceptable before mainnet (§9) but not after: it is
the only response to a break of ML-DSA (§15.2), and custody threat K5 stays open for accounts.

**`RotateKey`** (recommended before mainnet):
- A system transaction `system:rotate_key` from the account, carrying `new_pubkey` and
  `new_key_signature`. It is authorized by the account's current key (its normal transaction
  signature), and the new key proves possession by signing
  `MIRASET:ROTATE:v1 ‖ network_id ‖ address ‖ nonce ‖ new_pubkey`.
- Execution overwrites `pk:<address>` with the new key. The address does not change. Write-once
  becomes write-by-rotation; pruning protection stays.
- **Rule change required first**: today a key, carried or registered, must hash to the sender
  (`core::types::signer_key`). After a rotation the registered key no longer hashes to the
  address, and the old key still does, so the old key would still authorize transactions that
  carry it. With rotation, the rule becomes: if a key is registered for the sender, it is the
  only key that authorizes, and a carried key must equal it; if none is registered, the carried
  key must hash to the sender (first use).
- The per-byte fee applies; rotations are rare and carry two keys and two signatures.
- Validators are out of scope: their keys come from genesis and the set is static (vault
  ADR-0016). A validator key change is a new genesis, or a validator-set update once those
  exist; then block sync proofs (§13) must also be checked against historical sets.

**Adding an algorithm** (for example tag `3`, ML-DSA-65 alone, or an FN-DSA tag once FIPS 206
is final) is a consensus rule change, so a coordinated upgrade:
1. Implement the scheme behind the same module, with its own vectors, a differential oracle
   and fuzz targets, the same discipline as P6.
2. Ship verification dormant; activate it at a height or protocol version fixed in advance.
3. Accounts move with `RotateKey`; governance and coordinator keys through a parameter change
   (today a new genesis).
4. Only if a component is broken, refuse the old tag after a published cutoff. Keeping the
   hybrid costs 64 bytes per signature and 32 per key over ML-DSA alone, so there is no size
   reason to drop it.

### 15.5 Out of scope, recorded for later

- **Transport KEM (P7).** A hybrid key exchange for the validator transport (PQNoise hybrid XX
  or a `libcrux-psq` pre-shared key mixed into `snow`) and `X25519MLKEM768` for RPC behind TLS.
  Separate proposal; priority low (§15.2).
- **External-μ and HashML-DSA.** Not used by the chain; their vectors are not run.
- **Validator-set changes.** Sync proofs and the transport trust the current or genesis set;
  both need historical sets before set updates are enabled.
- **Signature aggregation.** None is production-ready for lattice schemes; certificates stay
  signature sets. Revisit if certificate size limits the validator count (about 17 KB at n = 5,
  226–340 KB at n = 100, from a quorum to every vote, with hybrid signatures; pruned past the
  retention window).
