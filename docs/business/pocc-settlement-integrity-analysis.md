# PoCC settlement integrity — analyst analysis

**Requirement ID:** `pocc-settlement-integrity`
**Date:** 2026-12-13
**Stage:** SDLC Analyst only; this artifact is a fix plan, not an implementation or architecture approval.
**Repository evidence:** `miraset-chain`, branch `dev`, `HEAD a054ae3` (ahead of `origin/dev` by one commit; worktree was clean before this artifact).
**Source boundary:** repository code/docs inspected read-only; knowledge-vault sources inspected read-only.

## Problem and opportunity

The supplied prior-audit findings identify five gaps in PoCC settlement integrity: receipts are paid when their containing block commits rather than after an application challenge/finalization process; the 40% capacity pool is never distributed; receipt commitments omit required job/epoch evidence; job costs are charged directly from client account balances rather than job escrow; and an authorized governance transaction can request an arbitrary slash without a linked adjudicated fault.

The current HotStuff implementation already has useful protections (authorized coordinator and registered-worker signatures, replay rejection, checked amount arithmetic, a client allowance, governance authorization for slashing, and consensus block finality). Those controls do not establish the missing application-level dispute, escrow, evidence, and measured-capacity invariants.

The intended business outcome is auditable, single-use settlement: a job payment and PoCC reward must be derived from an authorized, sufficiently anchored receipt; any required challenge period must complete before settlement; capacity emissions must be paid only from approved measured inputs; and a bond penalty must correspond to an authorized, evidence-backed fault. The accepted protocol architecture and current implementation target are not aligned, so production implementation is blocked pending the decision identified below.

## Requirement restatement

For each PoCC job, the settlement system shall retain a verifiable commitment to the required receipt fields, reserve payment in job-specific escrow, and settle the job no more than once only after the configured submission, challenge, and dispute-resolution conditions are met. Settlement shall pay only the verified job cost from that escrow, reconcile refunds according to an approved policy, and leave unrelated client funds untouched. Epoch rewards shall preserve the accepted 60% compute / 40% capacity split, with the capacity portion allocated only from approved measured uptime and VRAM inputs and otherwise carried forward. In a phase where slashing is authorized, it shall require an adjudicated qualifying fault and use an approved, bounded penalty rule rather than a caller-selected amount.

This restatement does **not** assert that receipt commitments prove correct inference or payment. Nor does it decide whether these rules belong in Sui Move, the experimental HotStuff application, or another system boundary.

## Stakeholders and intended users

- **Clients/requesters:** predictable, non-duplicative job charges; a defined dispute path and approved refund behavior.
- **Workers/GPU providers:** correct compute and capacity compensation, clear evidence standards, and protection from unsupported penalties.
- **Coordinator/scheduler:** a defined receipt schema, lifecycle, and retry-safe submission behavior.
- **Protocol/economics owners and authorized governance:** faithful execution of accepted reward, bond, and dispute decisions.
- **Validators, settlement operators, indexers, and auditors:** deterministic finalization, durable evidence, and distinct pending/challengeable/finalized/paid states.

Private worker/product services, customer payment-provider integrations, and the credit ledger remain outside this repository change unless an approved later requirement explicitly changes that boundary.

## Source-backed facts

| Fact | Evidence |
|---|---|
| Vault decision precedence keeps protocol ADR-0013 **Accepted**; ADR-0016 and ADR-0023 are **Proposed**. ADR-0023 does not supersede ADR-0013 before formal acceptance. | Vault `protocol/decisions/README.md` lines 35, 38, 45, 47–49; `protocol/decisions/0013-hybrid-sui-coordinator.md` lines 23–25; `0016-permissioned-hotstuff-network.md` and `0023-hotstuff-settlement-network-direction.md`, “Status”. |
| Accepted ADR-0013 makes Sui canonical for Phase 1–3 and assigns the off-chain coordinator a challenge-window/finalizer role; the Master Node submits finalized batches. It separately defers MIR staking/slashing from Phase 1 to Phase 2. | Vault `protocol/decisions/0013-hybrid-sui-coordinator.md` lines 38, 45, 68; `protocol/decisions/README.md` lines 35, 47–49. |
| The SOW describes job submission, challenge/dispute resolution, and authorized settlement as distinct steps. It identifies Sui-specific Phase 1–3 requirements and explicitly says they are not a specification for the proposed HotStuff target. | Vault `protocol/SOW.md` lines 22, 26, 143, 223–236, 266–274, 314–319. SOW status is “review”; it is canonical source material, not an accepted ADR. |
| PoCC is Proof of Compute **& Capacity**. Accepted ADR-0004 fixes the monthly emission pool at 60% compute / 40% capacity. | Vault `protocol/SOW.md` §§1, 6; `protocol/decisions/0004-reward-split-60-40.md` lines 14–26; `finance/simulations/financial_simulator.py` lines 163–170 independently carries the 0.60/0.40 split (cross-check only, not a consensus rule). |
| Rewards documentation separates prepaid user-to-worker job payments from protocol rewards. It calls for a receipt hash anchor and documents per-epoch reward formulas, escrow payment, and challenge/dispute behavior. | Vault `protocol/REWARDS.md` lines 19–25, 139–156, 206–212, 239–265; `protocol/SOW.md` §§6–8. |
| Accepted ADR-0007 requires worker bonds, separates worker/validator roles, and records a 10% base slashing penalty. Its settlement/fraud language requires a proven fault; it does not specify every evidence, cap, or appeal detail. ADR-0013 defers MIR staking/slashing in Phase 1. | Vault `protocol/decisions/0007-worker-bond.md` lines 17–31; `protocol/SOW.md` §§5.2, 8.3; `protocol/decisions/0013-hybrid-sui-coordinator.md` line 68. |
| Accepted ADR-0009 says the permissioned coordinator co-signs work receipts for settlement. The SOW and REWARDS call the coordinator signature optional; under the source map’s precedence, the accepted ADR controls unless formally superseded. | Vault `protocol/decisions/0009-coordinator-mvp.md` lines 23–34; `protocol/SOW.md` lines 221–236; `protocol/REWARDS.md` lines 129–156. |
| The SOW/REWARDS specify signed heartbeat observations and signed VRAM snapshots as capacity inputs; the SOW describes observer aggregation and a challenge opportunity. They provide example/suggested parameters, not a complete signer, sample, recipient, or rounding policy. Sui validators are not automatically capacity-reward recipients. | Vault `protocol/SOW.md` lines 105, 190–201; `protocol/REWARDS.md` lines 84–87, 105–123, 172–180; `protocol/decisions/0007-worker-bond.md` lines 27–31. |
| ADR-0018 is the accepted amendment governing hybrid Ed25519 + ML-DSA-65 account and receipt signatures for the experimental MIRASET chain; it does not change Sui verification. | Vault `protocol/decisions/0018-hybrid-post-quantum-signatures.md`, “Status boundary”/“Decision” (last reviewed 2026-12-05). |
| Under ADR-0009, both worker and coordinator signatures are required for MVP work receipts. For the accepted Sui target, ADR-0008’s receipt crypto applies; ADR-0018 explicitly governs the experimental MIRASET chain and does not change Sui verification. | Vault `protocol/decisions/0009-coordinator-mvp.md` line 27; `protocol/decisions/0008-crypto-suite.md` lines 15–35; `protocol/decisions/0018-hybrid-post-quantum-signatures.md` lines 41–47. |
| The public-chain/private-product boundary is accepted; private product services and payment systems are not made public merely by residing in a chain repository. | Vault `product/development/decisions/0001-public-chain-private-product-code.md`, “Decision” (last reviewed 2026-11-05). |
| Current code applies receipts in `BlockExecution::apply_receipt` and records a task as settled after client balance debit and worker-owner credit. The receipt type explicitly says there is no SOW challenge window; it treats `proof_hash` as opaque. The transition checks coordinator/worker authorization, worker bond, replay, client confirmation, allowance, and `tokens × price`. | Repository `src/core/types.rs` lines 500–555; `src/app/chain_app/execution.rs` lines 542–626; `src/app/chain_app.rs` lines 513–527. |
| `ComputeReceipt` currently has task/worker/model/proof identifiers, token/cost fields, confirmation, and signatures, but not the SOW’s `epoch_id`, request hash, response-stream hash, effective price, and start/end timestamps as separate bound fields. | Compare repository `src/core/types.rs` lines 519–555 with vault `protocol/SOW.md` lines 223–236 and `protocol/REWARDS.md` lines 139–156. |
| The reward config has 6000/4000 basis-point splits, but `capacity_measured` defaults to `false`; capacity scores are then zero and the undistributed amount rolls into the next epoch. Code comments say self-reported capacity must not earn rewards until signed measurements exist. | Repository `src/core/types.rs` lines 1458–1480, 1498–1638; `src/app/chain_app/execution.rs` lines 478–531. |
| Slashing is no longer callable by any account: `apply_worker_bond` checks a genesis governance key. However, the action carries caller-supplied `slash_amount` and `reason`; execution ignores the reason and applies the requested amount up to the worker’s active/unbonding bond. The declared 10% base constant is not used by this transition. | Repository `src/core/types.rs` lines 154–173; `src/app/chain_app/execution.rs` lines 412–437. |
| Existing E2E tests cover authorized receipts, duplicate task replay, governance epoch close, and unbond behavior, but the listed cases do not establish application challenge/finalization, escrow, or evidence-based slashing. | Repository `tests/pocc_settlement.rs` lines 88–227, 274–288, 362–418. |
| Root architecture docs mark HotStuff experimental/devnet-only and not production-ready. Engineering ADR-0003 chooses `hotstuff_rs` and Hexagonal Architecture for this Rust implementation; it does not supersede protocol ADR-0013. Engineering ADR-0004 is proposed and concerns HotStuff finality, not application settlement. | Repository `ARCHITECTURE.md`; `docs/adr/README.md`; `docs/adr/0003-hotstuff-rs-consensus-engine.md`; `docs/adr/0004-fast-path-finality.md`. |

## PM PRD review against accepted decisions

The PM PRD correctly leaves policy gaps explicit and remains blocked overall, but two questions it lists are answerable from accepted records and should not be carried as open protocol choices:

| PRD blocker | What authoritative evidence resolves | What remains open |
|---|---|---|
| Settlement target and broad boundary | Canonical production settlement is Sui for Phases 1–3 under accepted ADR-0013. The LCS receives/batches receipts, closes the challenge window and emits finalized batches; the Master Node submits them. The SOW keeps full receipt payload data off-chain and anchors a hash/minimal indexes on-chain; its job model and settlement invariants require prepaid job escrow. Proposed ADR-0023/0016 and engineering ADR-0003 do not supersede this. | This checkout contains the experimental HotStuff implementation, not the Sui Move settlement implementation. The requirement owner must confirm whether this repository work is limited to experimental behavior or whether the production implementation is a separate Sui-contract work item. Exact off-chain payload custody/retrieval is not assigned. State the applicable phase for worker slashing: ADR-0013 expressly defers MIR staking/slashing in Phase 1 to Phase 2. |
| Coordinator signature | Accepted ADR-0009 requires the permissioned coordinator to co-sign settlement receipts; the worker signature is required by SOW §6.3. Thus both signatures are the MVP requirement. The optional coordinator signature in SOW/REWARDS is a documentation conflict, not an unresolved choice under current ADR precedence. ADR-0008 applies to Sui receipt crypto; ADR-0018’s hybrid rule applies to the experimental MIRASET chain, not Sui. | No human decision is needed unless the owner wants optional coordinator signatures; that would require formally superseding ADR-0009 and reconciling the SOW/REWARDS. Record the present SOW/REWARDS wording as a documentation mismatch for its owners; do not edit the vault here. |
| Challenge and adjudication | The accepted SOW establishes that anyone can challenge incorrect reports during a governance-parameterized window, with example duration 10–20 minutes. It lists hash/field mismatch, invalid signatures, token-count inconsistency, and coordinator-assignment mismatch as dispute bases; proven worker fraud can affect rewards and trigger slashing/jailing. ADR-0013 assigns the LCS the window-closing/finalizer role. | Exact duration and boundary semantics, dispute adjudicator/authority, evidence threshold, resolution/appeal rules, and unresolved-dispute treatment are not established. |
| Capacity reward | Accepted ADR-0004 fixes the compute/capacity pool split at 60/40. REWARDS specifies the uptime/VRAM score and zero-denominator rollover. SOW/REWARDS describe signed heartbeat/resource inputs and observer aggregation. | Eligible recipient role is not settled (Sui validators are explicitly not automatic recipients); measurement authority, aggregation/sample treatment, whether suggested formula parameters become normative, and integer rounding/remainder allocation remain open. |
| Escrow | SOW/REWARDS require job-specific prepaid escrow of at least `JobCost = output_tokens × PRICE_PER_TOKEN`; settlement transfers the job cost to the worker. | They explicitly leave refund-versus-prepaid-retention of the remainder optional. Asset/custody, funding/reservation point, fees, cancellation, and partial-stream accounting remain open. |
| Slashing | Accepted ADR-0007 establishes mandatory worker bonds and a 10% base; the SOW lists qualifying evidence categories and consequences for proven fraud. | “10% base” does not define its denominator or a full schedule/cap. Evidence threshold, adjudicator, authority separation, appeal/repeat-fault behavior, and whether slashing is in scope for the selected phase remain open. |

The available engineering ADRs do not resolve these business-policy gaps: ADR-0003 selects the Rust consensus/app architecture only; ADR-0004 is still Proposed and changes a HotStuff commit rule, not application settlement. The engineering ADR register also says the original ADR-0001/0002 documents are not recovered; do not treat the register’s summaries as replacements for those records.

## Findings and recommended fix-plan

1. **Receipt settlement bypasses application challenge/finalization.** Preserve consensus block finality, but add an explicit job/epoch lifecycle so receipt inclusion is not equivalent to payment. Challengeable or disputed work must not be paid or counted as settled until the approved challenge/dispute condition is satisfied and finalization is authorized. Define late receipt and dispute cutoffs before coding.
2. **The 40% capacity pool is disabled in practice.** Do not merely flip `capacity_measured`: current inputs include worker VRAM/uptime but the code deliberately refuses to treat unverified self-reports as measurements. First approve and implement authenticated, epoch-scoped measurement inputs and their aggregation/provenance; then distribute the 40% pool according to the accepted formula. Preserve rollover for no eligible measurements/zero denominator and deterministic rounding.
3. **Receipt anchor is incomplete.** Specify a versioned canonical receipt commitment that binds the SOW-required job, epoch, worker identity, model, request/response commitments, output token count, effective price, timestamps, and required signatures. Store only the hash and approved minimal indexes on-chain; do not store prompts or outputs. A hash/signature is an audit commitment, not proof of correct inference.
4. **Job charge is not escrow-backed.** Replace direct debit of the client’s general account balance with an approved job-specific reservation/escrow lifecycle. At finalization, transfer only the verified job cost from that escrow and handle any remainder by an explicit refund/retention decision. Keep this flow separate from protocol reward issuance and from off-chain payment-provider/credit accounting.
5. **Slashing lacks evidence-bound amount rules.** Only implement slashing in a phase where it is authorized; ADR-0013 defers MIR staking/slashing out of Phase 1. In an authorized phase, retain authorization checks, but bind each slash to a specific adjudicated fault, receipt/job/epoch, and auditable reason. Enforce an owner-approved penalty calculation, caps, replay protection, and applicable dispute/appeal handling. ADR-0007’s 10% base is a source-backed input, not enough to invent the full penalty schedule; the ignored `reason` and unused constant need a PM/owner decision before implementation.

**Recommended order:** (a) confirm this repository’s scope and applicable phase against the already accepted Sui boundary; (b) have PM finalize the remaining lifecycle, receipt, escrow, capacity-measurement, and slashing rules; (c) only after the Requirement Gate passes, route work to the authorized implementation target and subsequent SDLC stages; (d) implement and test only after required human approvals. Do not implement both Sui and HotStuff settlement paths by assumption.

## Scope and non-goals

**In scope for the later implementation requirement:** the five business-logic findings above, subject to the applicable protocol phase; lifecycle and accounting invariants needed to address them; versioned receipt/state compatibility; RPC/event semantics if they change; tests and related documentation.

**Non-goals:** proving full inference correctness or adding ZK inference proofs; implementing worker inference, scheduler/control-plane, AiFinPay/x402 integrations, or the private customer credit ledger; selecting new tokenomics; changing validator consensus/finality, validator rewards, or repository visibility; copying or changing vault files; production deployment. This analyst stage changes no code and approves no architecture.

## Assumptions and unknowns

### Assumptions (explicit; PM/owners must confirm)

- The five findings in the request are the intended prior-audit scope. No prior audit report was found in the repository, so these labels are treated as user-supplied findings and checked against the current code rather than attributed to an unseen report.
- “Receipt settlement” means the application payment/reward transition, not mempool admission or HotStuff block commitment.
- “Escrow” means job-specific funds reserved before execution as described in the SOW/REWARDS; it does not imply a particular Move object, Rust state model, or custodian.
- The 60/40 split remains unchanged; capacity emissions must not be paid from unauthenticated/self-reported measurements.
- The accepted Sui/Move path is the canonical production target unless a later accepted ADR supersedes it. Work in this repository is not thereby production settlement authorization.

### Unknowns requiring decisions

1. **Repository/phase scope:** production target is resolved as Sui under ADR-0013, but this repository contains only the experimental HotStuff path. Confirm whether this repo-bound work is strictly experimental/devnet-only or whether the production fix is to be routed to the separately authorized Sui Move implementation. Also resolve whether the requirement’s slashing work is Phase 2, given ADR-0013’s Phase 1 deferral and its separate reference to dual-bond slashing in Move.
2. **Challenge policy:** exact submit cutoff and challenge-window duration/boundary; adjudicator and authority; evidence threshold; resolution/appeal rules; and unresolved-dispute treatment. The SOW establishes eligible challengers, example timing, and dispute categories but not these final policies.
3. **Capacity policy:** recipient role(s); measurement authority, signer/observer set, aggregation and missing/contradictory sample handling; whether suggested `U_MIN`, `VRAM_CAP_GIB`, `a`, and `b` become approved values; and integer rounding/remainder allocation.
4. **Escrow/accounting policy:** asset and custodian, funding/reservation point, fee treatment, cancellation/partial-stream handling, and whether the unused remainder is refunded or retained.
5. **Slashing policy:** qualifying fault taxonomy, evidence threshold, adjudicator/authority separation, denominator and schedule for the 10% base, cap, repeat-fault and unbonding behavior, and appeal/override policy.
6. **Compatibility and rollout:** receipt encoding/version, any existing experimental-chain state or pending receipts to migrate/reject, and how old clients/RPC consumers behave after schema changes.

Receipt co-signing is **not** an unresolved business decision under the current accepted ADRs: ADR-0009 requires both coordinator and worker signatures. The optional coordinator wording in SOW/REWARDS is a documentation mismatch. A change to optional co-signing would require an explicit superseding decision.

## Recommended acceptance-criteria candidates for PM

These are recommendations, not PM-approved criteria or a claim that the Requirement Gate is fully passed:

- **AC-1 — lifecycle:** a receipt progresses through explicit submitted/challengeable/disputed/resolved/finalizable/settled states (final state names to be agreed); no payment or reward attributable to it is exposed before the applicable challenge period closes and disputes are resolved. Retries and block replays cannot settle it twice.
- **AC-2 — receipt evidence:** a settled job has a canonical, versioned commitment binding all required receipt fields and both coordinator and worker signatures under the applicable target’s accepted cryptographic decision. A mismatch, invalid signature, missing required field, wrong epoch/price, or duplicate job is rejected atomically. Raw prompt/output content is absent from signed/durable public state.
- **AC-3 — escrow accounting:** accepted jobs are funded/reserved in job-specific escrow; settlement debits only that escrow and conserves value across worker payment, approved fees, and approved refund/retention. Insufficient, reused, unrelated, or already-consumed escrow is rejected without partial state changes.
- **AC-4 — capacity rewards:** with valid measured inputs, the configured capacity pool is allocated using the approved uptime/VRAM formula and exact rounding rule; with no eligible measurement or a zero denominator, the capacity pool rolls over. Results are deterministic across worker/input order and cannot be earned solely from self-reported values.
- **AC-5 — slashing:** in a phase where slashing is authorized, a slash cannot be submitted by an unauthorized actor or without a linked adjudicated qualifying fault; amount is derived from the approved rule and bounded by eligible bond; duplicate or unrelated slashes fail without state mutation. The governance reason and evidence reference remain auditable.
- **AC-6 — edge and accounting invariants:** epoch close is monotonic and single-use; challenged/late/invalid receipts cannot bypass the lifecycle; integer overflow/rounding remainders, partial escrow, unbonding, zero-job epochs, and absent capacity data follow documented outcomes.
- **AC-7 — status semantics:** RPC/events distinguish pending admission, committed receipt, challenge/dispute state, finalized settlement, and payment outcome; a committed block or receipt anchor alone is not represented as a paid/finalized job.

PM must replace these candidates with approved thresholds, roles, units, timing, and testable expected results. The project’s existing `docs/stories/miraset-chain-tests.md` explicitly marks the Testing Gate pending.

## Edge cases to carry into PM/QA refinement

- Receipt/challenge arrives at the submit cutoff, challenge deadline, or epoch rollover; disputed work remains unresolved at attempted epoch finalization.
- Duplicate/reordered submissions, retries, duplicate challenges, replay across jobs/epochs/networks, and finalization retries after uncertain persistence.
- Receipt has missing or inconsistent commitment fields, mismatched token count/price/epoch, invalid coordinator or worker signature, or a changed canonical encoding.
- Escrow is absent, insufficient, partially consumed, overfunded, canceled, or has a remainder; client and worker identities coincide; a worker unbonds or falls below its required bond while a job is challengeable.
- Capacity data is absent, late, contradictory, stale, duplicated, below uptime threshold, or produces a zero denominator; fixed-point division leaves a remainder.
- Slash request targets an unrelated worker/job, repeats a resolved fault, exceeds eligible stake, conflicts with unbonding, uses an unknown reason, or follows a compromised/revoked governance key.
- Consensus commit/finality and application challenge/finalization occur at different times; externally finalized Sui state and any local projections must not diverge into conflicting payment status.

## Affected modules and documentation

| Area | Likely impact (to be confirmed by Architect) |
|---|---|
| `src/core/types.rs` | Receipt fields/canonical encoding/signing bytes; job/epoch settlement states; capacity observation inputs; slash evidence and amount representation. |
| `src/app/chain_app/execution.rs` | Receipt application, escrow debit/release/refund, challenge/finalization transitions, capacity distribution, and evidence-bound slashing. |
| `src/app/chain_app.rs` | Deterministic block selection/validation and epoch lifecycle integration; do not equate consensus commit with application settlement. |
| `src/mempool/pool.rs` | Pending/disputed receipt admission, deduplication, expiry, and ordering if required by the approved lifecycle. |
| `src/rpc/server.rs` and `docs/rpc-v1.md` | State/event/API status changes and admission-vs-commit-vs-settlement semantics. |
| `src/storage/` and recovery tests | Durable state/schema versioning and atomic recovery for new escrow, receipt, dispute, and measurement records. |
| `tests/` / existing Rust tests | Unit, replay/property, E2E, boundary, and failure-atomicity coverage for each approved criterion. |
| `docs/business/`, future `docs/architecture/{slug}.md`, `docs/adr/`, `docs/stories/`, `docs/security/`, and `docs/reviews/` | PM PRD, Architect design/ADR, stories/assumptions/tests, security/review/DoD artifacts, as required by their later gates. |

These are candidate modules only. If production settlement remains Sui-based under ADR-0013, the actual contract implementation target is not in this checkout; a later Architecture Gate must identify the authorized implementation repository and scope without changing it in this analyst task.

## Risk indicators and blockers

- **High financial/business impact:** premature or duplicate payment, unsupported bond loss, and unallocated capacity emissions affect clients, workers, and protocol accounting.
- **High security/integrity sensitivity:** receipt signing, replay, dispute resolution, governance authority, escrow custody, and chain finality intersect.
- **Breaking-change risk:** receipt canonical bytes/signatures and persisted state may change; a version/compatibility plan is required.
- **High-risk SDLC classification recommended for SM:** payments and smart-contract/settlement behavior fall in the skill’s 0–20% autonomy band; Architecture, Security, and Code Review require explicit human approval. The formal per-story risk/autonomy assignment belongs to SM.
- **Implementation-boundary blocker:** accepted production settlement is Sui; Proposed ADR-0023/0016 do not authorize production HotStuff settlement, and this repository’s HotStuff path is experimental/devnet-only. Confirm whether to route the production work to the authorized Sui implementation or explicitly limit any chain-repo work to experimental behavior.
- **Business-rule blockers:** exact asset/ledger boundary, challenge lifecycle, measured-capacity evidence, escrow/refund policy, and slashing adjudication/amount rules remain unresolved.

## Prior DoD / knowledge follow-ups and AI-readable documentation

- No `docs/reviews/` directory, slug-specific prior DoD artifact, or prior-audit report was found in this checkout. The request’s five findings are therefore the only supplied prior-audit scope; no earlier DoD completion or follow-up closure can be verified.
- Existing repository artifacts are not a completed DoD: `docs/stories/miraset-chain-tests.md` says “Testing Gate: pending”; `docs/business/miraset-chain-prd.md` remains a draft with source verification pending; `ARCHITECTURE.md` says architecture approval is pending.
- `docs/architecture-research/open-decisions.md` still identifies settlement boundary, customer-credit representation, reservation/cancellation/partial-stream charging, and ADR-0007 bond mechanics under the HotStuff-vs-Sui design as unresolved. These block production implementation of this requirement.
- Vault `product/development/MVP_DELIVERY_REPORT.md` §2 records that contract implementation/tests/independent review remain open; §7 records backlog-document follow-ups for dispute-before-finalization and worker reward inputs. That report is dated 2026-10-15 and does not prove current implementation or close this requirement’s follow-ups. The current repository’s `docs/stories/e2e-funds-accrual.md` (2026-12-02) likewise documents no application challenge window and disabled measured-capacity rewards.
- The PM artifact `docs/business/pocc-settlement-integrity-prd.md` is present and explicitly marks the Requirement Gate BLOCKED. This analysis review resolves the production settlement target and receipt co-sign requirement from accepted records; it preserves the remaining business decisions below and does not change the PRD.
- AI-readable files present: `AGENTS.md`, `ARCHITECTURE.md`, `CONTRIBUTING.md`. `SECURITY.md` is absent, as are feature architecture docs under `docs/architecture/`, API docs under `docs/api/`, database docs under `docs/database/`, and review/DoD docs under `docs/reviews/`. Architecture/security docs must be created or updated by their owning later stages if the approved design changes those surfaces.
- The vault source map, canonical SOW/REWARDS, relevant accepted/proposed ADRs, engineering ADR records, code, and current docs were readable. The prior audit report and feature-specific DoD were not available; no vault file was modified.

## Prioritized human decisions needed before the Requirement Gate can pass

1. **P0 — Repository scope and slashing phase:** confirm whether the requested implementation is a separate production Sui/Move work item (the accepted target) or an explicitly experimental/devnet-only change in this HotStuff repository. State whether worker slashing is out of scope for Phase 1 or belongs to Phase 2; ADR-0013 expressly defers MIR staking/slashing in Phase 1 to Phase 2.
2. **P1 — Challenge/dispute policy:** set the exact submit cutoff and challenge-window duration/inclusivity; name the dispute adjudicator and its authority; define evidence threshold, resolution/appeal, unresolved-dispute treatment, and off-chain receipt-payload custody/retrieval. Existing SOW evidence categories and the “anyone may challenge” rule are the baseline, not a complete adjudication policy.
3. **P1 — Capacity awards:** name eligible recipient roles (not automatically Sui validators); approve the measurement signer/observer and aggregation/missing-data rules; confirm whether suggested scoring parameters are normative; define deterministic integer rounding and remainder allocation.
4. **P1 — Escrow/accounting:** identify the specific asset/custodian (the source says native-token-denominated but does not state whether SUI, MIR, or another approved asset is used in this Sui path); specify funding/reservation point, fees, cancellation/partial-stream accounting, and whether unused escrow is refunded or retained as prepaid balance.
5. **P1 — Slashing rule:** define fault taxonomy, evidence threshold and adjudicator/authority separation; specify the base for ADR-0007’s 10%, schedule/cap, repeat-fault and unbonding behavior, and appeal/override policy.

**Resolved from current accepted decisions:** MVP receipt settlement requires both worker and coordinator co-signatures (ADR-0009); SOW/REWARDS optional-coordinator wording is a documentation mismatch. If optional co-signing is desired, the owner must supersede ADR-0009. No decision is needed to choose Sui as the current accepted production settlement network; only the repository/phase scope above remains to be confirmed.

## Analyst-stage self-check

- [x] Analyst requirement is clearly defined and testably restated.
- [x] Business intent and relevant accepted decisions are understood; architecture/status conflicts are surfaced rather than silently resolved.
- [x] Assumptions, unknowns, edge cases, and implementation blockers are recorded.

The analyst-owned partial gate is complete. **The full Requirement Gate is not claimed as passed:** the PM PRD now records acceptance criteria, but the criteria remain unpassable until the human decisions above settle the blocked business policies.

## Handoff

`HANDOFF: BLOCKED | reason: business decisions remain on repository/phase scope, challenge adjudication, capacity recipients/measurement/rounding, escrow accounting, and slashing rules; receipt co-signing and accepted production target are resolved from existing ADRs | return_to: user`
