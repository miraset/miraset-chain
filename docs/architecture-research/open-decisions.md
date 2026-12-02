# 04 — Open decisions (acceptance gates)

> Status: research artifact enumerating unresolved gates that block either
> ADR-0016 acceptance or production deployment. Each item links to the source
> that leaves it open. None of these are pre-decided here.

## Acceptance gates for ADR-0016

| ID | Decision | Source | Blocks |
|----|----------|--------|--------|
| OD-01 | Accept/reject ADR-0016; if accepted, issue formal supersession entry for ADR-0013 (do not edit ADR-0013) | `ADR-0016:82`, `decisions/README.md:41` | Everything HotStuff-production |
| OD-02 | Re-baseline Sui-specific SOW, payment, pricing, release docs against ADR-0016 | `ADR-0016:81-82`, `SOW.md:22` | ADR-0016 acceptance |
| OD-03 | On-chain vs off-chain boundary for job data, receipt commitments, credit balances, rewards, payment references | `ADR-0016:55,91` | Settlement design |
| OD-04 | Whether customer credits are ever represented on-chain | `ADR-0016:55` | Token/credit boundary |

## Master account + validator admission

| ID | Decision | Source | Blocks |
|----|----------|--------|--------|
| OD-05 | Master-account eligibility policy, key custody, recovery, quorum, threshold vs HSM | `ADR-0016:43,86`, `architecture_overview.md:129` | Real-value operation |
| OD-06 | Validator voting power (equal vs stake-weighted) | `ADR-0016:86` | Consensus economics |
| OD-07 | Validator-set update + activation protocol (the R08 dynamic admission design) | `ADR-0016:43,86`, `ARCHITECTURE.md` R08 | Any runtime membership change |
| OD-08 | Emergency validator removal procedure + rehearsal evidence | `ADR-0016:43` | Incident response |

## Chain operations

| ID | Decision | Source | Blocks |
|----|----------|--------|--------|
| OD-09 | Chain genesis, chain ID, state/runtime upgrade authority | `ADR-0016:87` | Genesis launch |
| OD-10 | Networking / bootstrap, peer discovery, public RPC auth + rate limits | `ADR-0016:87` | Public exposure |
| OD-11 | Node storage / restore plan, backup retention | `ADR-0016:87` | Disaster recovery |
| OD-12 | Production committee size (`n ≥ 5`; target `n` and `f`) | `ARCHITECTURE.md` R06 | Topology |

## Payments + credits

| ID | Decision | Source | Blocks |
|----|----------|--------|--------|
| OD-13 | Credit unit, tiers/quotas/pricing, refund + chargeback policy | `ADR-0016:88` | Pricing launch |
| OD-14 | Reservation / cancellation / partial-stream charging rule | `ADR-0016:88` | Billing correctness |
| OD-15 | Exact AiFinPay event contract + merchant eligibility verification | `ADR-0016:88`, `ADR-0014` | Payment integration |
| OD-16 | Admission behavior during chain outage (reject / bounded accept / degrade) | `architecture_overview.md:97` | Resilience |

## Worker protocol + compute verification

| ID | Decision | Source | Blocks |
|----|----------|--------|--------|
| OD-17 | Versioned worker protocol contract, streaming/resume semantics | `ADR-0016:89` | Worker onboarding |
| OD-18 | End-to-end encryption / privacy boundary for prompts + outputs | `ADR-0016:89`, `architecture_overview.md:144` | Sensitive workloads |
| OD-19 | Measured latency / reconnect SLOs | `ADR-0016:89` | Production SLA |
| OD-20 | Compute-correctness verification strategy (sampling rate, reference hardware, `Q_i` inputs) | `SOW.md:93`, `ADR-0016:44` | Fraud resistance |
| OD-21 | BLS12-381 aggregate signature path in vendored `hotstuff_rs` (verify or implement) | `ADR-0008`, engineering ADR-0003 | Consensus efficiency |

## Benchmarks + abuse

| ID | Decision | Source | Blocks |
|----|----------|--------|--------|
| OD-22 | Benchmark suite/version, cadence, reproducibility, result verification | `ADR-0016:90` | Tier admission |
| OD-23 | Acceptable hardware identifiers (privacy-minimized) | `ADR-0016:90` | Privacy/legal |
| OD-24 | Blacklist evidence standard, appeal workflow, retention policy | `ADR-0016:90` | Provider fairness |

## Release

| ID | Decision | Source | Blocks |
|----|----------|--------|--------|
| OD-25 | Phased paid beta + production go/no-go gates | `ADR-0016:91`, `ADR-0015` (Proposed) | Launch |
| OD-26 | Independent security review scope + sign-off chain | `SECURITY.md` "Required controls" | Real-value operation |
| OD-27 | Legal review: token classification under permissioned operation | `ADR-0016:76` | Token launch |

## Suggested sequencing

1. **OD-01** — ADR-0016 accept/reject. Without this, nothing else is on a
   stable protocol foundation.
2. If accepted: **OD-02, OD-03, OD-04, OD-15** — re-baseline + boundaries.
3. Before any real value: **OD-05, OD-07, OD-08, OD-12, OD-21, OD-26** —
   master account, admission, topology, BLS, security review.
4. Before public pilot: **OD-13, OD-14, OD-16, OD-17, OD-20, OD-22, OD-24**.
5. Before broader release: **OD-09–11, OD-18, OD-19, OD-23, OD-25, OD-27**.

## Conflicts to surface during ADR-0016 review

- **ADR-0006** (subscription-only, no PAYG) vs ADR-0016's "credit packages" —
  reconcile pricing model in a superseding pricing decision if any accepted
  rule changes (`ADR-0016:68`).
- **ADR-0007** (mandatory worker bond for slashing) — confirm bond mechanics
  under HotStuff settlement vs the Sui Move escrow design.
- **REWARDS.md** formulas reference a Sui Move implementation that does not
  exist in the HotStuff path — rewards must be re-specified for HotStuff
  state transitions (`REWARDS.md:21` warning).
- **ADR-0013** revisit triggers (cost > 5% revenue, fee/finality change,
  Master Node key compromise) — if ADR-0016 is accepted, ADR-0013's revisit
  triggers transfer to the new chain's operational risks.
