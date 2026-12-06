# 05 — Post-quantum signatures: Rust library survey and migration assessment

> Status: **research artifact, not a protocol decision.** Vault
> `protocol/decisions/0008-crypto-suite.md` (Accepted, 2026-06-20) fixes the
> suite as Ed25519 + BLS12-381 + Blake3. Any move to post-quantum (PQ)
> algorithms needs a new protocol ADR that amends 0008, and an engineering ADR
> for the wire and storage format. Compiled 2026-12-03 on `research/arch-risks`.
> Crate versions are as published on crates.io on that date.
>
> Outcome (2026-12-06): vault ADR-0018, ADR-0019 and ADR-0020 amended 0008 and
> were implemented; the engineering record and its final state are
> `docs/adr/proposal-post-quantum-signatures.md` (§15). This survey is kept as
> the research it cites (§R.n) and is not updated further.

## 1. Summary

- **Hashes are fine.** SHA-256 (code) and Blake3 (ADR-0008) keep about 128-bit
  security against Grover. Nothing to migrate.
- **Every signature is quantum-breakable**: transactions, compute receipts,
  HotStuff votes and QCs, transport attestations, governance and coordinator
  keys. The Noise transport key exchange (X25519) is too. BLS12-381 from
  ADR-0008 is not PQ either.
- **The account model makes this worse.** An account *is* its Ed25519 public
  key (`src/core/types.rs:33-37`). Every key is public from the moment the
  account exists, so an attacker with a quantum computer could take any
  account, not only those that have already spent.
- **Use ML-DSA (FIPS 204, final).** FN-DSA (FIPS 206) is still a draft. SLH-DSA
  signatures are 8–50 KB, so it only fits rarely used cold keys.
- **The main cost is size, not CPU.** An ML-DSA-65 signature is 3 309 B instead
  of 64 B, and a public key is 1 952 B instead of 32 B. Verification is 2–5×
  slower than Ed25519 here, which is fine. No PQ scheme can aggregate
  signatures, so a QC grows linearly with the quorum. That goal of ADR-0008's
  BLS path has no PQ equivalent today.
- **The Rust crates are usable but young.** RustCrypto `ml-dsa` 0.1.2 has
  never been independently audited. `libcrux-ml-dsa` 0.0.12 is formally
  verified and fastest, but still 0.0.x. Both had verification-correctness
  advisories in 2026 (§3.3). In consensus code, a bug like that splits the
  validator set.
- **What to do: add crypto-agility now, before mainnet.** That means an
  algorithm tag, variable-length keys and signatures, and an address derived
  from a hash of the key, not the raw key. Then add a hybrid Ed25519 + ML-DSA
  scheme behind it. Doing this before genesis costs about 8–11
  engineer-weeks. After launch it becomes a hard fork plus a migration of
  every account (§7).

## 2. Where cryptography sits in miraset-chain today

| Use | Algorithm | Where | Size today | Quantum impact |
|---|---|---|---|---|
| Transaction auth; account identity = pubkey | Ed25519 | `src/core/types.rs:33-55, 316-372` | pk 32 B, sig 64 B, both hex in JSON | Forgeable; every account exposed |
| Compute receipts (coordinator + worker) | Ed25519 | `src/core/types.rs:574-673` | same | Forgeable |
| Governance / coordinator keys in `ProtocolParams` | Ed25519, checked as 32-byte hex | `src/core/types.rs:830-855` | 32 B | Protocol takeover |
| HotStuff votes, QCs (`SignatureSet` of `Option<[u8;64]>`), timeout votes, block advertisement | Ed25519 | `lib/hotstuff_rs/src/types/{crypto_primitives,data_types,signer}.rs` | QC = quorum × 64 B | Safety break (forged QCs) |
| Validator identity in `ValidatorSet` | `ed25519_dalek::VerifyingKey` | 261 refs in 40 files (`src`, `lib/hotstuff_rs`) | 32 B | — (structural) |
| Transport identity attestation | Ed25519 over the Noise static key | `src/network/noise.rs:1-50` | payload 104 B; `MAX_HANDSHAKE_MESSAGE` 1 024 | Live impersonation only |
| Transport key exchange | `Noise_XX_25519_ChaChaPoly_SHA256` (`snow` 0.10) | `src/network/noise.rs:30` | — | Store-now-decrypt-later of P2P traffic |
| Key files, remote signer | 32-byte Ed25519 secret | `src/keys.rs`, `src/signer/` | 32 B | — (format) |
| Hashing, state commitment | SHA-256 | `sha2` | — | None |
| Planned (ADR-0008) | BLS12-381 aggregates, Blake3 | not in code | 96 B aggregate | BLS forgeable; Blake3 fine |

How urgent each item is differs:

- **Signatures** are only at risk once a cryptographically relevant quantum
  computer (CRQC) exists. On this chain, though, the public keys are already
  published, so the change has to land *before* a CRQC does. NIST's draft
  IR 8547 proposes deprecating quantum-vulnerable signatures after 2030 and
  disallowing them after 2035. That is the planning horizon a regulator or
  partner will ask about.
- **The transport key exchange** is exposed to "record now, decrypt later".
  Consensus traffic becomes public in blocks anyway, so the value of doing
  this is low. Its priority is below the signatures.
- **Transport authentication** only has to hold for the length of a
  handshake. A future attacker gains nothing from recorded handshakes.

## 3. Rust library landscape (crates.io, 2026-12-03)

### 3.1 Standards status

| Standard | Algorithm | Status | pk / sig (B) |
|---|---|---|---|
| FIPS 204 | ML-DSA-44 / 65 / 87 | Final (Aug 2024) | 1 312 / 2 420 · 1 952 / 3 309 · 2 592 / 4 627 |
| FIPS 205 | SLH-DSA (SPHINCS+) | Final (Aug 2024) | 32 / 7 856 (128s) … 17 088 (128f) |
| FIPS 206 | FN-DSA (Falcon) | **Draft**, submitted for approval 2025-08-28; final expected late 2026–2027 | 897 / ~666 (512) · 1 793 / ~1 280 (1024) |
| FIPS 203 | ML-KEM (key exchange) | Final (Aug 2024) | — |
| — | Ed25519 (reference) | — | 32 / 64 |
| — | BLS12-381 (reference) | — | 48 / 96, aggregable |

### 3.2 Crates

| Crate | Version | All-time downloads (recent) | Kind | Assurance | Notes |
|---|---|---|---|---|---|
| [`ml-dsa`](https://crates.io/crates/ml-dsa) (RustCrypto) | 0.1.2 (2026-10-31) | 7.2 M (4.8 M) | Pure Rust, `no_std`, `signature` traits | **Never independently audited** (README) | CVE-2026-24850 (duplicate hint indices accepted, fixed 0.1.0-rc.4); GHSA-h37v-hp6w-2pp8 (`use_hint` rejects valid sigs, fixed 0.1.0-rc.5). Same trait family as our `ed25519-dalek`. |
| [`libcrux-ml-dsa`](https://crates.io/crates/libcrux-ml-dsa) (Cryspen) | 0.0.12 (2026-11-19) | 0.45 M (0.28 M) | Pure Rust + AVX2/NEON | Formally verified with hax/F* (panic freedom, functional correctness, secret independence; the scope claims vary somewhat between sources) | RUSTSEC-2026-0076 (hint decoding, fixed 0.0.8); **RUSTSEC-2026-0125 (AVX2-only `use_hint` verify bug, CVSS 8.2, fixed 0.0.9)**. Pre-1.0 API. Its ML-KEM sibling is the PQCA reference. |
| [`fips204`](https://crates.io/crates/fips204) / `fips205` / `fips203` | 0.5.0 (2026-10-23) | 1.7 M | Pure Rust, `no_std` | Not audited | Tracks the final FIPS text; slowest verifier in our run. |
| [`aws-lc-rs`](https://crates.io/crates/aws-lc-rs) | 1.19.0 | 350 M | Rust over C/asm AWS-LC (mlkem-native / mldsa-native) | AWS-LC FIPS 3.0 is CMVP-validated with ML-KEM; AWS-LC 4.0 ML-DSA has CAVP algorithm validation; the module validation was submitted | ML-DSA was behind an `unstable` feature in the rustls integration; **not confirmed** for 1.19.0. C toolchain dependency; strongest compliance story. |
| [`slh-dsa`](https://crates.io/crates/slh-dsa) (RustCrypto) | 0.2.0-rc.5 / 0.1.0 | 1.8 M | Pure Rust | Not audited | Only for cold, rarely used keys (genesis or governance root). |
| [`fn-dsa`](https://crates.io/crates/fn-dsa) | 0.4.0 (2026-07-22) | 0.2 M | Pure Rust | Not audited; standard not final | Watch only. Constant-time signing with floating point is the hard part. |
| `falcon-rs` | 0.4.0 | 23 k | Pure Rust | Self-reported KAT passes | Too young. |
| `pqcrypto-mldsa` / `-falcon` | 0.1.2 / 0.4.1 (2025-08) | 0.5 M | FFI to PQClean C | — | No release in 15 months; C FFI. |
| `oqs` (liboqs bindings) | 0.11.0 (2025-05) | 0.3 M | FFI to liboqs | liboqs is positioned for prototyping | Research use only. |
| [`clatter`](https://crates.io/crates/clatter) | 2.3.0 | 3.7 M | PQNoise: hybrid `Noise_hybridXX_25519+MLKEM768…` | Not audited | Closest to a drop-in PQ Noise. `snow` itself has no PQ handshake. |
| `libcrux-psq` | 0.0.12 | 60 k | Hybrid DH + KEM → PQ pre-shared key; snow-like API | — | Alternative: add a PQ PSK on top of our existing snow XX. |
| `ml-kem`, `libcrux-ml-kem`, `x-wing` | 0.3.4 / 0.0.12 / 0.1.1 | 19.6 M / 5.3 M / 2.5 M | KEMs | — | Only needed for the transport. |

### 3.3 What the advisories mean for a BFT chain

Every ML-DSA advisory in Rust in 2026 is a **verification** disagreement with
FIPS 204: either a valid signature is rejected or an invalid one is accepted.
In a wallet that is a usability bug. In consensus it is a **fork or halt**.
For example, RUSTSEC-2026-0125 affects only the AVX2 code path. Validators on
CPUs with AVX2 and validators without it would disagree on whether the same
QC is valid. Any library we adopt therefore needs:

1. pinned exact versions and `cargo audit` in CI;
2. differential testing of at least two implementations (for example
   `libcrux-ml-dsa` and `ml-dsa`) on NIST ACVP, Wycheproof and fuzzed inputs,
   checking that accept/reject agrees bit for bit;
3. the same verification path on every validator. Prefer a build that disables
   CPU-dependent backends for consensus verification, if the crate offers one
   (to be checked per crate);
4. hybrid signatures for validator keys (§5), so one ML-DSA bug cannot forge a
   QC.

## 4. Measurements

A scratch benchmark of one fixed 96-byte message, 2 000 iterations, release
build. The machine is an Intel i7-10870H, 16 threads, laptop, not isolated.
Read the numbers as ratios, not absolutes. ML-DSA signing has a
rejection-sampling loop, so its time depends on the message. A single fixed
message gives one sample of it.

| Operation | ed25519-dalek 2.2 | ml-dsa 0.1.2 (65) | ml-dsa 0.1.2 (44) | fips204 0.5 (65) | libcrux-ml-dsa 0.0.12 (65) |
|---|---|---|---|---|---|
| sign | 18 µs | 797 µs (≈ 1 000 µs averaged over 3 000 different messages) | 177 µs | 632 µs | **220 µs** (≈ 155 µs averaged) |
| verify | 29 µs | 104 µs | 76 µs | 154 µs | **65 µs** |
| keygen | — | 298 µs | — | — | — |

What this means for us, using the numbers from `docs/performance-baseline.md`
(≈ 2 200 committed items/s at the block cap, ≈ 750 B stored per item, 5
validators):

| Concern | Ed25519 today | ML-DSA-65 | Verdict |
|---|---|---|---|
| Mempool verify CPU at 2 200 items/s (once per item; `mempool::SignatureCache`) | 0.06 core | 0.14 core (libcrux) – 0.23 (RustCrypto) | Fine |
| Vote signing per view | µs | 0.2–0.8 ms | Fine within `max_view_time` 2 s |
| QC verify, n = 5 (quorum 4) | 0.12 ms | 0.26 ms | Fine |
| QC verify, n = 100 (quorum 67) | 2 ms | 4.4 ms, parallelisable | Acceptable |
| QC size, n = 5 | 256 B | 13.2 KB | Fine |
| QC size, n = 100 | 4.3 KB | 222 KB per block | Visible at 17 blocks/s (3.8 MB/s per peer) |
| Tx on the wire / at rest (sig + pk) | 96 B raw (256 hex chars incl. `sender`) | 5 261 B raw; 14.4 KB if kept as hex JSON with `sender` = pubkey | **Must change format** |
| Stored bytes per item (100 tx + 20 receipts per block; a receipt carries 2 signatures) | ≈ 750 B, of which ≈ 270 B are keys and signatures stored as hex text | ≈ 4.45 KB hybrid (binary, keys registered once, 32-byte addresses); 4.4 KB pure ML-DSA-65; 3.3 KB ML-DSA-44 | ≈ 6× (4.5× with ML-DSA-44); at capacity 145 → ≈ 850 GB/day |
| Idle chain, 1 block/s, n = 5 (each block stores its justify QC) | ≈ 1.5 KB/block → 130 MB/day | ≈ 14.7 KB/block → ≈ 1.3 GB/day (≈ 460 GB/year) | ≈ 10×; n = 100: ≈ 226 KB/block → ≈ 19.5 GB/day |
| Block bandwidth at capacity (120 items × sig) | 7.7 KB/block | ≈ 400 KB/block | ≈ 6.7 MB/s leader → each peer at 17 blocks/s |
| Transport attestation payload | 104 B (< 1 024 limit) | 5 269 B | Raise `MAX_HANDSHAKE_MESSAGE` to ~6 KB |
| Secret key file | 32 B seed | 32 B seed (FIPS 204 ξ) | Format survives; add an algorithm tag |

## 5. Scheme choice

| Option | For | Against |
|---|---|---|
| **A. Hybrid Ed25519 + ML-DSA-65; both must verify** (recommended for validators, governance and receipts) | Safe if either scheme breaks, including the young ML-DSA code; matches the IETF composite-signature direction | Two keys and verifications; +96 B on top of ML-DSA |
| B. Pure ML-DSA-65 | Simplest end state | Relies entirely on the youngest code in the stack |
| C. ML-DSA-44 instead of 65 | 27 % smaller signatures, faster signing | NIST category 2, not 3; weaker margin for long-lived account keys. An option for validator vote keys that rotate often (**owner decision**) |
| D. FN-DSA-512 | About 5× smaller signatures than ML-DSA-65 | Standard not final; signing is hard to make constant-time; immature crates. Revisit after FIPS 206. |
| E. SLH-DSA | Smallest keys, most conservative assumptions | 8–17 KB signatures, slow signing; only for genesis or governance root keys |
| F. Keep BLS12-381 aggregation (ADR-0008) | Constant-size QC | Not PQ. No PQ scheme aggregates today: quorum or threshold PQ signatures are research (2026 preprints). STARK-aggregated hash signatures cost 128–377 KB per proof. |

Recommendation: **A, using ML-DSA-65.** Treat C as an owner decision for
validator-only keys. Mark ADR-0008's BLS aggregation path (OD-21, R-A20) as
"not PQ". Do not build it unless the owner accepts that it will have to be
replaced later.

Library: use **`libcrux-ml-dsa` as the primary implementation**, because it is
formally verified and fastest. Put it behind our own `SignatureScheme` trait
and run **RustCrypto `ml-dsa` as a differential oracle in CI** (§3.3).
Re-evaluate `aws-lc-rs` once ML-DSA is stable in its API, if FIPS 140-3
validation becomes a customer requirement.

## 6. Migration design (pre-mainnet path)

### 6.1 Crypto-agility first (needed whatever the algorithm)

1. **Tagged keys and signatures:** `PublicKey { alg: u8, bytes: Vec<u8> }` and
   `Signature { alg: u8, bytes: Vec<u8> }`, with a fixed maximum length per
   tag checked before allocation. This replaces `[u8; 64]` (`SignatureBytes`)
   and `ed25519_dalek::VerifyingKey` throughout `hotstuff_rs` and `src`.
2. **An address separate from the key:** `address = H(domain ‖ alg ‖ pubkey)`,
   32 bytes. This keeps the size of `sender` and `recipient` fixed, and keeps
   MSR-C Bech32m `msrc1…` addresses stable when keys rotate. The full public
   key is sent once, in the account's first transaction or a `RegisterKey`
   transaction, then stored in state. Later transactions carry only the
   signature.
3. **Binary canonical encoding** for signatures and keys in blocks and
   storage. Hex in JSON is acceptable at the RPC edge only.
4. **Key rotation transaction:** `RotateKey { new_alg, new_pubkey }`, signed
   by the old key and by the new key (proof of possession).
5. **Validator identity by key hash:** `ValidatorSet` is keyed by `H(pubkey)`.
   The full key is stored once per epoch, and its algorithm can change through
   a validator-set update.
6. **Fee by bytes:** price signature bytes explicitly, so larger PQ
   transactions pay for the storage they use.

### 6.2 Then PQ

7. A hybrid scheme tag (`Ed25519+ML-DSA-65`). Both keys are derived from one
   32-byte master seed through domain-separated HKDF, so `src/keys.rs`, the
   0600 key-file format and the remote-signer custody model
   (`proposal-validator-key-custody.md`) barely change.
8. HotStuff: votes, timeout votes, block advertisements and `SignatureSet` use
   the hybrid tag. Size limits are recomputed for votes, QCs, block-sync
   responses and `PROGRESS_MSG_BUFFER_BYTES`.
9. Transport: the attestation uses the hybrid validator key, and
   `MAX_HANDSHAKE_MESSAGE` goes up to about 6 KB. That is still a small
   pre-authentication bound.
10. Optional, low priority: PQ key exchange through `clatter` (hybrid XX) or a
    `libcrux-psq` PQ PSK mixed into the existing `snow` handshake. For RPC
    behind TLS, rustls can use the hybrid `X25519MLKEM768` group.

### 6.3 If this lands after mainnet

- Hard fork at a set height, after which only tagged formats are accepted.
- Ed25519 accounts move by signing `RotateKey` while Ed25519 is still safe. A
  later cutoff height disables Ed25519-only authorization.
- Accounts not moved by the cutoff are frozen. Recovery needs an owner-defined
  policy, for example a zero-knowledge proof that the owner knows the seed the
  Ed25519 key came from. That is research-grade.
- Every client, wallet, worker and the coordinator ship together. This is why
  doing §6.1 before genesis is much cheaper.

## 7. Effort estimate (pre-mainnet, one engineer familiar with the code)

| Slice | Content | Estimate |
|---|---|---|
| S1 | Crypto-agility types, `SignatureScheme` trait, tagged encoding in `src/core`, RPC, genesis, `ProtocolParams` | 2–3 wk |
| S2 | Patch `hotstuff_rs`: generic validator key and signature types, `SignatureSet`, size bounds (new MIRASET_PATCHES entry) | 2–3 wk |
| S3 | ML-DSA backend (libcrux) + hybrid scheme + KAT, ACVP, Wycheproof and differential tests against RustCrypto `ml-dsa` | 1–1.5 wk |
| S4 | Addresses as hashes, key registration and rotation transactions, byte-based fees | 1.5–2 wk |
| S5 | Transport attestation and limits, remote-signer protocol, key files with algorithm tag | 1 wk |
| S6 | Re-run the 8.5.3 measurement campaign; storage and pruning implications | 1 wk |
| **Total** | | **≈ 8.5–11.5 engineer-weeks** |

After mainnet, add the coordinated fork, a rollout to wallets and workers, and
account migration with a freeze policy. Expect several times this.

## 8. Risks introduced or changed

| ID (proposed) | Risk | Severity | Mitigation |
|---|---|---|---|
| R-PQ1 | Ed25519 accounts and validators forgeable by a future CRQC; all account keys public today | 4 (time-dependent) | §6.1 before genesis; §6.2 before 2030 planning horizon |
| R-PQ2 | ML-DSA library verification bug → validator disagreement (fork or halt) | 4 | Hybrid scheme, pinned versions, differential CI, uniform backend |
| R-PQ3 | Storage and bandwidth ≈ 5× per item | 3 | Binary encoding, key registration, byte fees, pruning decision (perf finding 16) |
| R-PQ4 | ADR-0008 BLS aggregation is not PQ; building it is work to be replaced | 3 | Owner decision before OD-21 work starts |
| R-PQ5 | HSM and KMS support for ML-DSA is narrow (AWS KMS supports it since 2025-06) | 2 | The remote-signer abstraction already exists; the scheme tag goes through `SignRequest` |

## 9. Owner decisions needed

1. Should the PQ path amend ADR-0008 (a new protocol ADR), and is it a mainnet
   requirement or post-launch work?
2. Is crypto-agility (§6.1) a pre-genesis requirement? Recommended: **yes**.
3. Hybrid Ed25519 + ML-DSA-65 (recommended) or pure ML-DSA, and ML-DSA-44 for
   validator vote keys?
4. Stop the BLS12-381 aggregation work (OD-21 / R-A20), or accept it as
   temporary?
5. Is FIPS 140-3 validation a requirement? (It would move the library choice
   to `aws-lc-rs`.)

## Sources

- [ml-dsa crate README (no audit)](https://docs.rs/crate/ml-dsa/0.1.1/source/README.md)
- [CVE-2026-24850 (ml-dsa duplicate hints)](https://nvd.nist.gov/vuln/detail/CVE-2026-24850)
- [GHSA-h37v-hp6w-2pp8 (ml-dsa use_hint)](https://advisories.gitlab.com/pkg/cargo/ml-dsa/GHSA-h37v-hp6w-2pp8/)
- [RUSTSEC-2026-0125 (libcrux-ml-dsa AVX2 use_hint)](https://rustsec.org/advisories/RUSTSEC-2026-0125)
- [RUSTSEC-2026-0076 (libcrux-ml-dsa hint decoding)](https://rustsec.org/advisories/RUSTSEC-2026-0076)
- [Cryspen: verified ML-KEM / libcrux](https://cryspen.com/post/ml-kem-verification/), [formally verified PQC](https://cryspen.com/post/fospqc/), [PSQ](https://cryspen.com/post/psq-announce/)
- [AWS-LC FIPS 3.0 with ML-KEM](https://aws.amazon.com/blogs/security/aws-lc-fips-3-0-first-cryptographic-library-to-include-ml-kem-in-fips-140-3-validation), [AWS-LC PQ updates](https://aws.amazon.com/blogs/security/make-post-quantum-cryptography-updates-routine-with-aws-lc/), [AWS KMS ML-DSA](https://aws.amazon.com/about-aws/whats-new/2025/06/aws-kms-post-quantum-ml-dsa-digital-signatures)
- [rustls-post-quantum (aws-lc-rs-unstable ML-DSA)](https://docs.rs/crate/rustls-post-quantum/0.2.3/source/README.md)
- [FIPS 206 status (NIST pqc-forum)](https://groups.google.com/a/list.nist.gov/g/pqc-forum/c/1HXzjlMUU6Y/m/HUXz-ml0AQAJ), [NIST FIPS 206 presentation](https://csrc.nist.gov/presentations/2025/fips-206-fn-dsa-falcon)
- [clatter (PQNoise in Rust)](https://docs.rs/crate/clatter/latest)
- [PQ signatures for blockchains (preprint)](https://arxiv.org/pdf/2611.34229), [BFT PQ quorum signatures (preprint)](https://arxiv.org/pdf/2607.17700), [PQ signature overview](https://alinush.github.io/post-quantum-signatures)
- crates.io API, 2026-12-03 (versions and download counts)
- Benchmark: scratch crate outside the repo (`ed25519-dalek` 2.2, `ml-dsa` 0.1.2, `fips204` 0.5.0, `libcrux-ml-dsa` 0.0.12)
