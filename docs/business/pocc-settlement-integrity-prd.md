# PoCC settlement integrity — product requirements

**Requirement ID:** `pocc-settlement-integrity`
**Date:** 2026-12-13
**Stage:** SDLC PM
**Status:** Draft; **Requirement Gate BLOCKED** pending the decisions below. This PRD is not implementation or production authorization.

## Outcome

Make PoCC job payment and rewards auditable and single-use: receipt inclusion or consensus commitment alone must not trigger application settlement; receipts must commit to the required evidence fields; job payments must be funded and spent through job-specific escrow; capacity rewards must use eligible measured inputs; and any worker slash must be authorized, evidence-linked, and limited by an approved penalty rule.

Receipt hashes and signatures are commitments to submitted data; they do not prove correct inference or payment by themselves.

## Scope and source boundary

This PRD covers the five findings in the analyst artifact: challenge/finalization, the accepted 40% capacity pool, receipt anchors, job-specific escrow, and evidence-bounded slashing. It does not choose an architecture or settle an open business policy.

The current accepted protocol decision, ADR-0013, selects Sui for canonical settlement in Phases 1–3. ADR-0023 and ADR-0016 remain Proposed; the repository describes HotStuff as experimental/devnet-only. Therefore, this PRD does not authorize applying experimental HotStuff behavior as production settlement. The implementation target and on-/off-chain boundary must be confirmed before Architecture work proceeds.

## User stories

1. **Client:** As a client, I want a committed receipt to remain unpaid while it can still be challenged or is disputed, so that block inclusion is not mistaken for completed application settlement.
2. **Worker:** As a worker, I want payment and PoCC rewards to depend on a complete, verifiable receipt anchor and eligible capacity evidence, so that compensation follows the approved rules.
3. **Worker:** As a bonded worker, I want a slash to be tied to a proven, qualifying fault and an approved bounded penalty, so that unsupported or excessive bond loss is prevented.
4. **Settlement operator/auditor:** As an operator or auditor, I want retries, disputes, and epoch closure to preserve single-use and value-conservation invariants, so that settlement can be reconciled from finalized records.

## Acceptance criteria

The criteria define observable outcomes without filling in the unresolved policy values. A criterion that depends on an unapproved policy is not implementable or passable until that policy is recorded.

### AC-1 — Application challenge and finalization lifecycle

- Given a receipt has been admitted or included in a committed consensus block, when its application challenge/finalization conditions have not been met, then the job’s settled status remains false and the receipt causes **zero** job-payment transfer and **zero** attributable reward payout.
- Given the approved challenge period is still open, or a dispute is unresolved, when epoch/job finalization is attempted, then finalization is rejected or deferred with no payment, reward, or settlement-state mutation.
- Given the approved challenge period has closed and all disputes are resolved under the approved policy, when an authorized finalization is applied, then the job transitions to the approved final state at most once.
- Repeating finalization, replaying the receipt, or retrying after an uncertain response must not produce a second payment, reward, or state transition.
- Tests must distinguish consensus commitment from application settlement and exercise the approved challenge-deadline boundary. The duration, boundary inclusivity, eligible challengers, evidence format, resolver, and unresolved-dispute outcome are not specified here.

### AC-2 — Complete receipt anchor

- For every settled job, the canonical receipt payload whose hash is anchored must bind the SOW/REWARDS minimums as separately represented fields: job ID, epoch ID, worker identity, model ID, request hash, response-stream hash, output-token count, effective price per token, start and end timestamps, and required signatures. The anchor stores only the receipt hash and approved minimal indexes.
- A missing required field, invalid required signature, or mismatch between committed fields and the job’s approved constraints must prevent settlement and leave all affected balances, allowances, reward totals, and replay markers unchanged.
- A mutation to any bound field must change the commitment; duplicate job/receipt replay must not settle again.
- Public/durable anchor state must contain only the receipt hash and approved minimal indexes, not raw prompt or output content.
- Receipt anchoring is not accepted as proof that the reported computation or payment is true. The source documents conflict on whether the coordinator signature is optional; the signature rule must be resolved before this criterion can pass.

### AC-3 — 40% capacity reward allocation

- For each epoch with an approved total reward budget, the capacity pool must equal **40%** of that budget under the approved integer-allocation rule; the separate compute pool remains **60%** as recorded by accepted ADR-0004.
- Capacity rewards may be credited only from the capacity pool and only to the recipient role(s) designated by an approved role mapping. Inputs must be eligible, epoch-scoped measured uptime and available-VRAM observations; worker self-report alone must not make a worker eligible.
- For a governance-approved parameter set, calculate the source-defined score as `ScoreVal_i = U_i^a × n_vram_i^b`, where `n_vram_i = min(V_i, VRAM_CAP_GIB) / VRAM_CAP_GIB`, and apply the approved eligibility threshold and normalization. Results must be deterministic for the same committed inputs, regardless of input order.
- Total capacity rewards credited in an epoch must not exceed its capacity pool. When there are no eligible scores or the denominator is zero, the undistributed capacity pool must roll over as specified by the MVP REWARDS rule.
- Tests must cover valid measurements, absent/invalid measurements, below-threshold uptime, VRAM saturation, zero denominator, and deterministic allocation. Measurement provenance, recipient role, governance parameter values, and integer rounding are unresolved; suggested REWARDS values are not treated as approved values.

### AC-4 — Job-specific escrow, not settlement-time account debit

- Before execution is eligible for settlement, the approved job-specific escrow must be funded for at least the approved job cost. Settlement must debit only that job’s escrow; it must not debit the client’s unrelated native-account balance or another job’s escrow.
- For a finalized receipt, the worker payment must equal `output_tokens × the approved effective epoch price`, subject to the source-approved payment rule. An insufficient, missing, already-consumed, or unrelated escrow must fail without partial mutation.
- Across escrow, worker payment, any approved fee, and the approved remainder disposition, total value must be conserved; retries and replay must not consume the escrow twice.
- Tests must cover insufficient funding, overfunding, duplicate settlement, cancellation/partial execution, and a nonzero remainder once each outcome is approved.
- The source permits either refunding unused escrow or retaining it as prepaid balance; it does not select one. Asset/ledger boundary, funding point, cancellation and partial-stream charges, fee handling, and remainder disposition remain unresolved and cannot be inferred here.

### AC-5 — Evidence-bounded worker slashing

- A slash must be rejected unless it references a specific worker and qualifying fault, and the evidence has been validated and adjudicated under the approved evidence and authority policy.
- An unproven, invalid, missing, unrelated, or already-consumed evidence reference must not change bond, rewards, worker status, or other account state.
- The amount must be computed under the approved penalty rule, be no greater than the eligible bond and the approved fault-specific cap, and must not be a caller-selected arbitrary amount. Replaying a resolved fault must not apply another slash.
- Tests must cover invalid/unadjudicated evidence, wrong worker or fault linkage, duplicate evidence, amount/cap boundaries, and a bond insufficient to cover the approved penalty.
- Accepted ADR-0007 records a 10% base slashing penalty but does not define the base to which it applies or the complete penalty schedule, evidence threshold, adjudicator, appeals, or cap for this requirement. This PRD does not infer those rules or slashing authority from the experimental governance-key implementation.

### AC-6 — Atomicity and status visibility

- Any rejected receipt, challenge, finalization, escrow operation, reward allocation, or slash must leave all related state unchanged.
- Read/status surfaces must distinguish at least admission, consensus commitment, challenge/dispute state, application finalization, and payment outcome. A committed block or receipt anchor alone must not be reported as paid or application-finalized.
- Epoch close, settlement, reward distribution, escrow consumption, and slashing must be single-use under retries/replays. Arithmetic overflow and invalid source data must fail closed rather than partially applying value changes.

## Edge cases and negative paths

| Area | Required cases and expected result |
|---|---|
| Challenge/finalization | Receipt committed before application finalization; challenge just before/at/after approved deadline; unresolved dispute at attempted close; late receipt; duplicate/reordered challenge; finalization retry after uncertain response. No premature or duplicate payment/reward. |
| Receipt anchor | Missing or mutated field; wrong job/epoch/price; token count over job constraint; invalid worker/coordinator signature; duplicate job across epochs; noncanonical or unsupported schema; private prompt/output accidentally included. Reject atomically and preserve privacy. |
| Capacity | Missing, stale, late, duplicated, contradictory, or unauthenticated observations; uptime below approved threshold; VRAM above cap; zero eligible workers/zero denominator; rounding remainder; input-order variation. No self-reported-only payout; deterministic result or approved rollover. |
| Escrow | Missing/insufficient/overfunded escrow; cancellation; partial stream; nonzero remainder; wrong job/client; concurrent or replayed settlement; worker and client identity edge case; failed payment after escrow consumption. No unrelated balance debit or duplicate consumption. |
| Slashing | Evidence absent, invalid, disputed, or not adjudicated; wrong worker/job/epoch; repeated fault; amount at/above cap; insufficient or unbonding stake; revoked/compromised authority; unresolved appeal. No state change unless the approved policy authorizes the specific outcome. |
| Cross-boundary | Consensus finality and application challenge/finalization occur at different times; stale projections or external settlement acknowledgments. Status must not claim payment before the applicable application and payment outcomes are confirmed. |

## Priority and sequencing

All five requirements are **P0 for any implementation that changes settlement value or worker bond state**. Sequence work only after the blockers below are decided: establish requirement scope and policy; then Architecture can select the authorized implementation boundary and data/state contracts; then stories and risk classification can be prepared. This PRD does not authorize implementation, production use, or a settlement-network change.

## Out of scope

- Full inference-correctness proofs or new ZK proof systems.
- Worker inference runtime, scheduler, private credit ledger, payment-provider integrations, or customer-facing product services.
- Changing tokenomics, the accepted 60/40 pool split, validator consensus/finality, or accepted ADR history.
- Selecting an architecture, settlement network, escrow custodian, adjudicator, challenge schedule, or penalty schedule.
- Production deployment or representing experimental HotStuff behavior as production-approved.

## Source evidence and unresolved decisions

Read-only inputs: `docs/business/pocc-settlement-integrity-analysis.md`; `docs/business/knowledge-sources.md`; `docs/business/miraset-chain-prd.md`; `docs/business/miraset-chain-requirements-baseline.md`; `docs/architecture-research/open-decisions.md`; `docs/stories/e2e-funds-accrual.md`; `docs/rpc-v1.md`; `ARCHITECTURE.md`; `docs/adr/README.md` and `docs/adr/0003-hotstuff-rs-consensus-engine.md`. Canonical vault inputs: `protocol/SOW.md` §§4, 6–8; `protocol/REWARDS.md` §§1–8; decision index; accepted ADR-0004, ADR-0007, ADR-0009, ADR-0013, ADR-0018, and public/private-boundary decision. Proposed ADR-0016 and ADR-0023 are treated as proposed, not accepted.

The Requirement Gate remains blocked until the analyst/orchestrator obtains explicit owner decisions on:

1. **Target and boundary:** Does this requirement govern the currently accepted Sui settlement path, experimental HotStuff behavior only, or a formally approved successor? Confirm the on-/off-chain ownership of receipt, payment, rewards, and evidence. ADR-0013 remains Accepted; ADR-0023/0016 remain Proposed.
2. **Challenge lifecycle:** Define submit cutoff and challenge-window duration/boundary semantics, who may challenge, evidence format, adjudicator/resolver authority, dispute outcomes, and handling of unresolved disputes. REWARDS/SOW examples do not establish the final values or policy.
3. **Receipt contract:** Resolve coordinator-signature optionality versus accepted ADR-0009 co-signing; identify the authoritative receipt schema and whether all SOW-required fields apply to the selected settlement target.
4. **Capacity rewards:** Name the eligible reward recipient role(s) despite the accepted separation of worker and validator roles; approve authoritative measurement source/signers, aggregation/provenance, invalid or missing-sample treatment, scoring parameters, and integer rounding.
5. **Escrow and accounting:** Specify asset and ledger boundary, escrow funding/reservation point and authority, cancellation/partial-stream handling, fee treatment, and whether unused escrow is refunded or retained as prepaid balance.
6. **Slashing:** Define qualifying faults, evidence standard, adjudicator and authority, what the accepted 10% base applies to, penalty/cap rules, repeated faults, unbonding/insufficient bond, appeal, and any governance override.

These are business requirements needed to make the criteria passable, not Architecture choices delegated to the next stage.

## Requirement Gate self-check

- [x] Requirement is clearly defined at the outcome/invariant level.
- [x] Measurable acceptance criteria are recorded, with decision-dependent values left explicit rather than invented.
- [x] Edge cases and negative paths are identified.
- [ ] Business requirements are fully understood: lifecycle authority/timing, escrow policy, measurement and reward recipients, and evidence-bound slashing remain unresolved.

**Gate outcome: BLOCKED.** The artifact captures testable invariants but cannot pass the Requirement Gate while the listed policy decisions remain open.

## Handoff

`HANDOFF: BLOCKED | reason: business decisions required for target/boundary, challenge and adjudication policy, receipt signature rule, capacity measurement/recipient/rounding, escrow accounting, and evidence-bound slashing | return_to: sdlc-analyst`
