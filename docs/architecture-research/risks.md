# 02 — Risk register

> Status: research artifact. Severities use a DREAD-like score
> (Damage / Reproducibility / Exploitability / Affected users /
> Discoverability), 1–5 each, averaged. **Not** a formal threat-model sign-off.
> Each risk cites the source that establishes it.

## Risk index

| ID | Title | Severity | Layer | Status |
|----|-------|----------|-------|--------|
| R-A01 | ADR-0016 not accepted; building on a Proposed decision | 5 | Process | Open |
| R-A02 | HotStuff implementation is experimental/devnet-only | 5 | Consensus | Open |
| R-A03 | PoCC does not prove correct inference | 5 | Work | Open |
| R-A04 | Worker self-report spoofing (tokens, VRAM, uptime) | 4 | Work | Open |
| R-A05 | Master account single point of compromise / SPOF | 5 | Consensus | Open |
| R-A06 | No dynamic validator-set admission yet | 4 | Consensus | Open |
| R-A07 | 4-validator liveness halt; n≥5 requirement | 4 | Consensus | Open |
| R-A08 | Payment / credit / settlement are 3 state machines without idempotent reconciliation | 4 | App | Open |
| R-A09 | AiFinPay integration not verified; redirects treated as payment | 4 | App | Open |
| R-A10 | Inference delivery blocks on chain (liveness coupling) | 3 | App | Mitigated (design) |
| R-A11 | Benchmark spoofing / false-positive bans | 3 | Work | Open |
| R-A12 | Privacy/legal exposure from device identifiers | 3 | Work | Open |
| R-A13 | Customer credit ≠ MIR conflation | 3 | Econ | Open |
| R-A14 | Sybil via VRAM splitting | 2 | Econ | Mitigated (cap) |
| R-A15 | Permissioned chain = centralization / regulatory framing | 3 | Process | Open |
| R-A16 | Key custody not specified (validator, master, worker) | 4 | Consensus | Open |
| R-A17 | Outbox/settlement reconciliation during chain outage | 4 | App | Open |
| R-A18 | Encrypted-payload privacy boundary for prompts/outputs undefined | 4 | Work | Open |
| R-A19 | 3-chain commit latency vs UX expectations | 3 | Consensus | Open |
| R-A20 | BLS threshold signing not implemented in current HotStuff mode | 4 | Consensus | Open |

---

## R-A01 — ADR-0016 not accepted; building on a Proposed decision

- **Severity:** 5 (Damage 5 / Reprod 5 / Exploit 5 / Affected 5 / Discov 5)
- **Layer:** Process / governance
- **Evidence:** `vault decisions/README.md:33-42` records ADR-0016 as
  **Proposed**; ADR-0013 (Sui) remains the accepted settlement decision.
  `knowledge-sources.md` requires explicit supersession; Proposed documents
  "do not silently supersede" accepted ones.
- **Impact:** Engineering work toward HotStuff-as-L1 proceeds without the
  protocol mandate that would justify ignoring the Sui path. Re-baselining
  Sui-specific SOW/payment/release docs is gated on acceptance
  (`ADR-0016:81-82`).
- **Mitigation:**
  - Run the ADR-0016 acceptance gate with a written supersession entry for
    ADR-0013 (do not edit ADR-0013 itself).
  - Until accepted, label all HotStuff engineering as experimental/devnet-only
    (already enforced via `experimental_mode = true`, `ARCHITECTURE.md` R12).
  - Maintain Sui fallback parity until the supersession is signed.
- **Owner:** Protocol owner / project owner.

## R-A02 — HotStuff implementation is experimental/devnet-only

- **Severity:** 5
- **Layer:** Consensus
- **Evidence:** `README.md` ("experimental, devnet-only"); `ADR-0016:80`
  ("experimental HotStuff implementation and current four-node compose sample
  are a starting point for engineering discovery only"); `ARCHITECTURE.md` R06
  lists upstream defects patched in the vendored copy.
- **Impact:** Production-grade safety, dynamic membership, secure
  administration, throughput, packet-loss behavior, and DR are unproven.
- **Mitigation:**
  - Complete R03–R12 backlog items (`ARCHITECTURE.md` table) with tests.
  - Run fault injection: partitions, leader loss, equivocation, corruption,
    reconfiguration (`SECURITY.md` "Required controls").
  - Independent security review before any real-value operation.
- **Owner:** Engineering.

## R-A03 — PoCC does not prove correct inference

- **Severity:** 5
- **Layer:** Work
- **Evidence:** `knowledge-sources.md` "PoCC terminology correction";
  `ADR-0016:44` ("benchmarks complement, but do not replace, consensus block
  validation and are not proof that inference output is correct");
  `SOW.md:93` lists "Fully trustless proof of correct inference" as
  out-of-scope for MVP.
- **Impact:** A worker can return garbage output signed correctly and still
  pass receipt-level validation. Quality multiplier `Q_i` is `1` in MVP
  (`REWARDS.md:91`), so no economic penalty for incorrect content.
- **Mitigation:**
  - Sampling-based verification: rerun a fraction of jobs on reference
    hardware and compare `response_stream_hash`.
  - Customer feedback signal (down-votes, retries) as a soft `Q_i` input.
  - Future: real ZK proof of execution (deferred per `SOW.md:93`).
  - Document explicitly to customers: receipt = authorship + accounting, not
    correctness.
- **Owner:** Protocol + product.

## R-A04 — Worker self-report spoofing (tokens, VRAM, uptime)

- **Severity:** 4
- **Layer:** Work
- **Evidence:** `SOW.md:205` ("soft attestation: punish only for egregious
  mismatch"); `REWARDS.md:259-269` notes sybil and token-report fraud; workers
  self-emit `ResourceSnapshot` (`SOW.md:200-204`).
- **Impact:** Inflated `output_tokens` → inflated `ComputeReward`; inflated
  `vram_avail` → inflated `ValidatorReward`; faked uptime → capacity payout.
- **Mitigation:**
  - Mandatory worker bond (`ADR-0007`) gives slashable skin in the game.
  - Multiple independent observers for uptime (`REWARDS.md:267-269`).
  - Coordinator-signed assignment prevents fake jobs inflating token counts
    (`REWARDS.md:274-276`).
  - Challenge window disputes set `P_i(e) = 0` and trigger slashing
    (`REWARDS.md:264-265`).
  - Periodic + risk-triggered benchmark challenges (`ADR-0016:44,56`).
- **Owner:** Protocol.

## R-A05 — Master account single point of compromise

- **Severity:** 5
- **Layer:** Consensus
- **Evidence:** `ADR-0016:43,77` ("high-impact master-account risk");
  `ADR-0013:63` flagged analogous hot-key risk on the Sui Master Node.
- **Impact:** Compromised master key → unauthorized validator admission →
  consensus takeover (admit enough Byzantine validators to exceed `f`).
- **Mitigation:**
  - Threshold custody (e.g., 3-of-5) or HSM/offline workflow
    (`architecture_overview.md:129`).
  - Master key cannot sign customer jobs, worker receipts, or routine API
    requests (`architecture_overview.md:129`).
  - Emergency revocation + rotation procedures, rehearsed.
  - Membership activation boundary (not instant effect) to allow detection
    window (`ADR-0016:43`).
- **Owner:** Operations + security.

## R-A06 — No dynamic validator-set admission yet

- **Severity:** 4
- **Layer:** Consensus
- **Evidence:** `ARCHITECTURE.md` R08 ("Keep dynamic validator-set
  reconfiguration disabled ... until an on-chain transition proof and
  activation boundary are approved"); `architecture_overview.md:131`
  ("existing HotStuff test mode uses a configured validator roster; this does
  not demonstrate dynamic on-chain validator admission").
- **Impact:** Cannot safely onboard/remove validators at runtime; every
  membership change requires a coordinated restart or remains impossible.
- **Mitigation:**
  - Specify and implement on-chain validator-registry transition + activation
    boundary as a prerequisite for production.
  - Until then, treat validator set as fixed at genesis with documented
    restart-based change procedure.
- **Owner:** Engineering + protocol.

## R-A07 — 4-validator liveness halt; n ≥ 5 requirement

- **Severity:** 4
- **Layer:** Consensus
- **Evidence:** `ARCHITECTURE.md` R06 ("equal-power 4-validator set halts
  finality while any one validator is down; use n ≥ 5 for crash-fault
  testing").
- **Impact:** A 4-validator devnet (current sample) is not a viable production
  topology — one crash stops finality.
- **Mitigation:**
  - Production committee size `n ≥ 5`, ideally `n ≥ 7` for `f = 2` headroom.
  - Geographic/host redundancy per validator.
  - ADR-0004 (fast-path 2-chain at supermajority) if accepted would reduce
    latency but is itself Proposed and not a fix for the n=4 halt.
- **Owner:** Engineering.

## R-A08 — Three state machines without idempotent reconciliation

- **Severity:** 4
- **Layer:** Application
- **Evidence:** `ADR-0016:78` ("Payment-provider events, customer credit
  accounting, inference execution, and blockchain settlement are separate
  state machines requiring idempotent reconciliation; a chain transaction is
  not proof of a paid checkout or correct inference").
- **Impact:** Double credit grants, double debits, lost reservations, chain
  vs ledger drift, refund/chargeback race conditions.
- **Mitigation:**
  - Unique business idempotency keys per payment/order/job/attempt
    (`architecture_overview.md:99`).
  - Durable outbox for settlement events (`ADR-0016:54`).
  - Reconciliation process compares finalized chain events with credit/job
    ledger on a schedule; alert on drift.
  - Refunds are separate ledger events; they do not erase consumed inference
    (`architecture_overview.md:96`).
- **Owner:** Application engineering.

## R-A09 — AiFinPay integration not verified

- **Severity:** 4
- **Layer:** Application
- **Evidence:** `ADR-0014` Accepted as provider choice, but
  `architecture_overview.md:157` ("public capability and merchant eligibility
  are not proof of a ready integration"); `ADR-0016:38` ("A browser redirect
  or screenshot is not payment evidence").
- **Impact:** Pending, failed, refunded, or ambiguous payments could grant
  credits; duplicate webhooks could double-grant.
- **Mitigation:**
  - Verify the exact AiFinPay event contract, signatures, finality,
    idempotency, refund behavior before integration.
  - Authenticate provider events (HMAC/signature), validate order/amount/
    currency/merchant/final status (`ADR-0016:38`).
  - Grant credits only in one durable transaction after verified event.
- **Owner:** Payments engineering.

## R-A10 — Inference delivery blocks on chain (liveness coupling)

- **Severity:** 3
- **Layer:** Application
- **Evidence:** `ADR-0016:54` ("Inference delivery must not wait for a block,
  epoch close, or payment-provider callback after admission").
- **Impact:** If mis-implemented, a chain stall delays customer streams.
- **Status:** Mitigated in design (decoupled by construction) but must be
  enforced in code.
- **Mitigation:**
  - Admission + streaming from control plane; settlement is asynchronous.
  - Define admission behavior during chain outage (reject? queue? bounded
    accept?) explicitly — currently an open decision (`open-decisions.md`).
- **Owner:** Application engineering.

## R-A11 — Benchmark spoofing / false-positive bans

- **Severity:** 3
- **Layer:** Work
- **Evidence:** `ADR-0016:79` ("Hardware benchmarks and device signals can be
  spoofed or produce false positives").
- **Impact:** Cheaters pass benchmarks; honest providers get banned.
- **Mitigation:**
  - Versioned benchmark suite with reproducible thresholds.
  - Risk-triggered + scheduled challenges, not one-shot decisions.
  - Quarantine before ban; permanent ban requires its own evidence + appeal
    (`ADR-0016:56,90`).
- **Owner:** Protocol + operations.

## R-A12 — Privacy / legal exposure from device identifiers

- **Severity:** 3
- **Layer:** Work
- **Evidence:** `ADR-0016:45,79,90` requires privacy/legal review, retention
  limits, and minimum pseudonymous signals.
- **Impact:** Collecting IP/MAC/serial without review → regulatory liability
  and provider churn.
- **Mitigation:**
  - Collect minimum pseudonymous signals needed for abuse detection.
  - Retention limits, access controls, appeal/correction path.
  - Privacy/legal sign-off before collecting any device identifier.
- **Owner:** Legal + operations.

## R-A13 — Customer credit ≠ MIR conflation

- **Severity:** 3
- **Layer:** Economics
- **Evidence:** `ADR-0017` (Accepted): credits are non-transferable units
  bound to MSR-C, not MIR; `SOW.md:101`; `architecture_overview.md:94`.
- **Impact:** Marketing or UI conflating "credits" with "tokens" creates
  regulatory/expectation risk and accounting errors.
- **Mitigation:**
  - Strict terminology in UI, docs, and APIs.
  - Credits never appear as on-chain transferable balances unless a future
    ADR explicitly decides so (`ADR-0016:55`).
- **Owner:** Product + legal.

## R-A14 — Sybil via VRAM splitting

- **Severity:** 2
- **Layer:** Economics
- **Evidence:** `REWARDS.md:259-261`.
- **Impact:** Splitting one GPU across many worker IDs to farm capacity
  rewards.
- **Status:** Mitigated by `VRAM_CAP_GIB` saturation and minimum worker bond
  (`ADR-0007`, `REWARDS.md:261`).
- **Mitigation:** Keep bond + cap; monitor split-worker patterns.
- **Owner:** Economics.

## R-A15 — Permissioned chain = centralization / regulatory framing

- **Severity:** 3
- **Layer:** Process
- **Evidence:** `ADR-0016:76` ("Permissioned membership centralizes
  admission").
- **Impact:** "Decentralized inference network" claims must be qualified;
  possible regulatory classification differences vs permissionless chains.
- **Mitigation:**
  - Honest product framing: "permissioned, MIRASET-operated."
  - Legal review of token classification under permissioned operation.
- **Owner:** Product + legal.

## R-A16 — Key custody not specified

- **Severity:** 4
- **Layer:** Consensus
- **Evidence:** `ADR-0016:43,86` ("Protect the master signing authority
  separately ... evaluate threshold custody, recovery, rotation, and emergency
  revocation before real-value operation"); engineering
  `proposal-validator-key-custody.md` approved for one host only.
- **Impact:** Lost or leaked validator/master/worker keys → safety break or
  takeover.
- **Mitigation:**
  - Per-role key custody: validator keys in protected adapters with rotation;
    master in threshold/HSM; worker keys scoped and rotatable.
  - Reject implicit fallback keys in non-dev persistent mode (`ARCHITECTURE.md`
    R12).
  - Cross-host signer depends on transport identity (`proposal-transport-identity.md`).
- **Owner:** Security + operations.

## R-A17 — Outbox/settlement reconciliation during chain outage

- **Severity:** 4
- **Layer:** Application
- **Evidence:** `architecture_overview.md:97` ("A chain outage must not
  create free access or silently lose accepted jobs; admission behavior during
  outages must be specified").
- **Impact:** Outbox grows unbounded; double-settlement on recovery; lost
  settlement events.
- **Mitigation:**
  - Bounded outbox with retry + reconciliation.
  - Define outage admission policy (reject new / bounded accept / degrade
    tiers).
  - Recovery procedure replays outbox against chain with idempotency keys.
- **Owner:** Application engineering.

## R-A18 — Privacy boundary for prompts/outputs undefined

- **Severity:** 4
- **Layer:** Work
- **Evidence:** `architecture_overview.md:144` ("Do not put plaintext
  workloads on-chain by default; document worker access and retention before
  accepting sensitive workloads"); `ADR-0001` (engineering) excludes prompts
  from signed/durable chain state.
- **Impact:** Sensitive customer data leaks via worker logs, receipts, or
  on-chain commitments.
- **Mitigation:**
  - Plaintext never on-chain (only `request_hash`, `response_stream_hash`).
  - Worker retention/encryption policy; ephemeral storage default.
  - TEE/iso evaluation per `SOW.md:46` reference to `DATA_SECURITY.md`.
- **Owner:** Security + product.

## R-A19 — 3-chain commit latency vs UX expectations

- **Severity:** 3
- **Layer:** Consensus
- **Evidence:** `ADR-0003:57`; `ADR-0013:64` references 60–90 sec finality
  lag (same order for custom L1).
- **Impact:** Customers may confuse "stream returned" with "finalized"; UI
  must distinguish.
- **Mitigation:**
  - UI shows "delivered" vs "settled" distinctly.
  - ADR-0004 fast-path (Proposed) would reduce to 2-chain at supermajority.
- **Owner:** Product + engineering.

## R-A20 — BLS threshold signing not implemented in current HotStuff mode

- **Severity:** 4
- **Layer:** Consensus
- **Evidence:** `ADR-0008` (Accepted) selects BLS12-381 for validator
  aggregate signatures; engineering ADR-0003 mentions Ed25519 threshold phase
  certificates. Need to verify BLS path is wired in vendored `hotstuff_rs`.
- **Impact:** Without aggregate signatures, message complexity and verification
  cost scale worse than the `O(n)` design claim.
- **Mitigation:**
  - Confirm BLS12-381 aggregation path in the vendored HotStuff; if missing,
    add or document the Ed25519-aggregation substitute.
- **Owner:** Engineering.
- **Verification status:** Unverified — needs code inspection of
  `lib/hotstuff_rs` signing path.

---

## Severity rollup

| Severity | Count | IDs |
|---|---|---|
| 5 (critical) | 4 | R-A01, R-A02, R-A03, R-A05 |
| 4 (high)     | 9 | R-A04, R-A06, R-A07, R-A08, R-A09, R-A16, R-A17, R-A18, R-A20 |
| 3 (medium)   | 6 | R-A10, R-A11, R-A12, R-A13, R-A15, R-A19 |
| 2 (low)      | 1 | R-A14 |

## Top-priority gates before any real-value operation

1. Accept or reject ADR-0016 (R-A01) — unblocks every other item.
2. Master-account threshold custody spec (R-A05, R-A16).
3. Dynamic validator-set admission design (R-A06).
4. Production fault injection on `n ≥ 5` committee (R-A02, R-A07).
5. Compute-correctness sampling/verification plan (R-A03).
6. AiFinPay contract verification + idempotent credit grant (R-A09, R-A08).
