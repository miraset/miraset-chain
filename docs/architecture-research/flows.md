# 03 — End-to-end flows

> Status: model of the proposed ADR-0016 target. Sources cited per step.
> Numbers in brackets `[n]` reference step IDs used in `risks.md` and
> `open-decisions.md`.

## Flow A — Payment → credit grant

```
[1] Customer picks a credit package + tier on the website
        │
        ▼
[2] Website creates a durable payment order (own idempotency key)
        │
        ▼
[3] AiFinPay processes the order through a contractually verified integration
        │  (NOT a browser redirect, NOT a screenshot, NOT a pending webhook)
        ▼
[4] AiFinPay emits an authenticated final payment event
        │  - verified signature / HMAC
        │  - order_id, amount, currency, merchant, final status
        ▼
[5] Payment verifier validates event authenticity + finality + idempotency
        │  - reject duplicate / out-of-order / pending / failed / refunded
        ▼
[6] Credit ledger: ONE durable transaction records verified payment AND
    grants inference credits exactly once to the customer's MSR-C (msrc1…)
        │  - credits are non-transferable, not MIR, not withdrawable
        │  - access enabled up to MSR-C balance + tier limits
        ▼
[7] Customer can now submit inference (Flow B)
```

**Sources:** `ADR-0016:38,51`, `ADR-0017`, `architecture_overview.md:91-99`.
**Risks touched:** R-A08, R-A09, R-A13.

## Flow B — Inference request → streamed result

```
[8]  Customer submits inference request (web API or wallet/CLI), signed by
     MSR-C key, with selected model + tier
        │
        ▼
[9]  Control plane: authenticate, authorize, check tier + MSR-C balance
        │
        ▼
[10] Control plane ATOMICALLY reserves max allowed credit cost for the job
     (unique job_id + attempt_id idempotency keys)
        │
        ▼
[11] Scheduler selects healthy tier-eligible worker (VRAM, model, uptime,
     policy) and sends a SIGNED, EXPIRING assignment over the outbound
     worker gRPC stream
        │  - coordinator signature prevents spoofed jobs (REWARDS.md:274)
        ▼
[12] Worker verifies assignment + model policy, runs inference on local
     backend, streams output chunks back to control plane
        │
        ▼
[13] Control plane relays stream to customer (HTTPS/SSE) and records usage
     incrementally
        │
        ▼
[14] On completion / failure / timeout / cancellation:
     - apply approved charging rule ONCE
     - release unused reserved credits
     - store signed receipt + outbox settlement event
        │  - inference delivery does NOT wait for a block (ADR-0016:54)
        ▼
[15] Customer sees "delivered" (UI must distinguish from "settled")
```

**Sources:** `ADR-0016:52-55`, `architecture_overview.md:95-99`,
`SOW.md:362-380`.
**Risks touched:** R-A03, R-A04, R-A10, R-A17, R-A19.

## Flow C — Worker registration + capacity reporting

```
[W1] Provider installs wallet/worker package + supported inference backend
        │
        ▼
[W2] Provider creates/unlocks worker identity (separate key from any
     validator key), registers declared GPU/model/capacity, requests tier
        │
        ▼
[W3] Worker runs baseline benchmark, opens authenticated OUTBOUND gRPC
     connection to control plane (no inbound port needed for residential)
        │
        ▼
[W4] Worker emits signed ResourceSnapshot periodically:
        - vram_total_gib, vram_avail_gib, gpu_model, bandwidth
        │  - soft attestation in MVP; punish only egregious mismatch
        ▼
[W5] Worker emits signed heartbeats every 30–60s to observers
        │  - observers aggregate reachability per epoch → Uptime U_i(e)
        ▼
[W6] Periodic + risk-triggered benchmark challenges run; results signed
     with challenge_id + test_version + measurements
        │  - control plane validates freshness, consistency, eligibility
        ▼
[W7] Tier eligibility, availability, and anomaly flags update under
     explicit rules; anomalies → bounded quarantine, not instant ban
```

**Sources:** `SOW.md:188-205`, `REWARDS.md:100-113`,
`architecture_overview.md:112-121`, `ADR-0016:40,44,56`.
**Risks touched:** R-A04, R-A11, R-A12, R-A18.

## Flow D — Per-epoch settlement → reward distribution

```
[E1] During epoch e (60 min):
     - workers submit JobResults + anchor receipt_hashes
     - observers commit uptime aggregates
     - snapshots time-average into V_i(e)
        │
        ▼
[E2] submit_window closes; challenge_window opens (10–20 min)
        │  - anyone can challenge incorrect reports:
        │    receipt hash mismatch, bad signatures, token count inconsistency,
        │    coordinator-assignment mismatch
        ▼
[E3] challenge_window closes; authorized Master Node submits finalize_epoch
     to HotStuff chain (signed PTB equivalent)
        │
        ▼
[E4] HotStuff validators execute deterministic settlement:
     - verify canonical encoding + signatures + price_per_token = epoch param
     - verify each job settled only once, output_tokens ≤ max_tokens
     - compute EpochBatch merkle root, total_verified_tokens
     - 3-chain commit → finality
        │
        ▼
[E5] Rewards distributed per REWARDS.md formulas:
     - R_total(e) split 60% compute / 40% capacity (ADR-0004)
     - ComputeReward_i = R_comp * AdjTokens_i / Σ AdjTokens
       (AdjTokens = T_i * Q_i * P_i; P_i=0 on fraud)
     - ValidatorReward_i = R_val * ScoreVal_i / Σ ScoreVal
       (ScoreVal = U_i^a * n_vram_i^b; 0 if U_i < U_MIN)
     - empty pool → roll over (MVP)
        │
        ▼
[E6] Slashing if bonded worker proven fraudulent:
     - slash worker bond (ADR-0007), remove epoch rewards, possibly jail
        │
        ▼
[E7] Finalized events indexed; reconciliation compares chain vs credit
     ledger vs payment vs jobs; alert on drift
```

**Sources:** `SOW.md:311-337`, `REWARDS.md:159-198`,
`ADR-0004:16-26`, `ADR-0007`.
**Risks touched:** R-A03, R-A04, R-A13, R-A17, R-A20.

## Flow E — Validator admission (proposed; not yet implemented)

```
[V1] MIRASET operates genesis network, publishes chain ID, node software,
     key requirements, peer/RPC config, upgrade policy, eligibility criteria
        │
        ▼
[V2] Applicant provisions isolated validator node, submits public validator
     identity + operational evidence via onboarding process
        │
        ▼
[V3] MIRASET reviews eligibility; master account signs authorized registry
     transition (threshold custody recommended)
        │  - master key cannot sign customer jobs / receipts / routine API
        ▼
[V4] Validator becomes active ONLY at consensus-safe membership activation
     boundary (not instant); key + peer endpoint must match admitted record
        │
        ▼
[V5] All admission/removal/upgrade/rotation/recovery audited + rehearsed
```

**Sources:** `architecture_overview.md:123-131`, `ADR-0016:43`.
**Risks touched:** R-A05, R-A06, R-A16.
**Status:** Dynamic admission disabled today (`ARCHITECTURE.md` R08).

## Flow F — Chain outage / recovery behavior (open)

```
[O1] Chain stalls or is unavailable
        │
        ▼
[O2] Control plane must decide admission policy during outage:
     - (a) reject new inference (strict)
     - (b) bounded accept with delayed settlement (risk: free access)
     - (c) degrade tiers
        │  *** THIS IS AN OPEN DECISION — see open-decisions.md OD-08 ***
        ▼
[O3] Outbox accumulates settlement events with retry backoff
        │
        ▼
[O4] On chain recovery: replay outbox against chain with idempotency keys
        │  - reconciliation must catch any double-settlement or drift
        ▼
[O5] Post-incident audit of outbox backlog, credit ledger, chain state
```

**Sources:** `architecture_overview.md:97`.
**Risks touched:** R-A10, R-A17.
**Status:** Unresolved.

## Cross-flow invariants

1. **Chain tx ≠ paid checkout ≠ correct inference** — three separate state
   machines (`ADR-0016:78`).
2. **Receipt hash proves authorship + accounting, not correctness**
   (`ADR-0016:44`).
3. **Credits ≠ MIR** — credits non-transferable, MSR-C bound (`ADR-0017`).
4. **Worker key ≠ validator key ≠ master key** — separate custody
   (`architecture_overview.md:87`).
5. **Inference delivery must not block on block/epoch/callback**
   (`ADR-0016:54`).
6. **Every settled job has an on-chain `receipt_hash` anchor** (`SOW.md:389`).
7. **A job is settled only once; `price_per_token` must equal epoch param**
   (`SOW.md:323-325`).
