# MIRASET Chain — Architecture & Risk Research

Status: **Research artifact, not a protocol decision.** Compiled in the
`arch-risks-research` worktree to model the proposed HotStuff/PoCC target
architecture, enumerate risks, and surface open gates. Nothing here amends,
supersedes, or accepts any protocol ADR. Source citations point to the
authoritative vault and repository ADRs at the cited revisions.

## Important status boundary

- Accepted settlement decision today: **ADR-0013 (Sui L1 + LCS + Master Node)**.
- Proposed direction under review: **ADR-0016 (self-hosted permissioned
  HotStuff chain)** — **Proposed**, not yet accepted.
- The `miraset-chain` HotStuff implementation is **experimental/devnet-only**
  (`README.md`, `ARCHITECTURE.md`, engineering ADR-0003/0004).
- "MIRASET operates HotStuff as production consensus" is a hypothesis being
  modelled here, not an established fact.

## Documents in this pack

| # | File | Purpose |
|---|------|---------|
| 01 | [architecture.md](architecture.md) | Component map, layers, roles, trust boundaries, diagrams |
| 02 | [risks.md](risks.md) | Risk register with severity, evidence, mitigations, owners |
| 03 | [flows.md](flows.md) | End-to-end request / payment / settlement / reward flows |
| 04 | [open-decisions.md](open-decisions.md) | Unresolved gates that block acceptance or production |
| 05 | [post-quantum-migration.md](post-quantum-migration.md) | PQ signature libraries in Rust, measurements, migration cost |

## Source map (consulted for this pack)

| Concern | Source | Status |
|---|---|---|
| Accepted settlement | vault `protocol/decisions/0013-hybrid-sui-coordinator.md` | Accepted |
| Proposed HotStuff | vault `protocol/decisions/0016-permissioned-hotstuff-network.md` | Proposed |
| Credits (MSR-C) | vault `protocol/decisions/0017-inference-credits-msr-c-client-address.md` | Accepted |
| Reward split | vault `protocol/decisions/0004-reward-split-60-40.md` | Accepted |
| PoCC model | vault `protocol/SOW.md` | Review |
| Reward formulas | vault `protocol/REWARDS.md` | Approved |
| Crypto suite | vault `protocol/decisions/0008-crypto-suite.md` | Accepted |
| Worker bond / roles | vault `protocol/decisions/0007-worker-bond.md` | Accepted |
| Engineering consensus | repo `docs/adr/0003-hotstuff-rs-consensus-engine.md` | Accepted |
| Fast-path finality | repo `docs/adr/0004-fast-path-finality.md` | Proposed |
| Architecture proposal | repo `ARCHITECTURE.md` | Proposed |
| Threat model | repo `SECURITY.md` | Draft |
| Product architecture | vault `product/development/architecture_overview.md` | Draft |

## How to read this pack

1. Start with `architecture.md` to see the component model and trust boundaries.
2. Cross-reference `risks.md` against each component/flow.
3. Use `flows.md` to trace a single inference request from payment to reward.
4. Treat `open-decisions.md` as the acceptance gate list for ADR-0016.

## Caveats

- ASCII diagrams are illustrative; they are not a deployment topology.
- Risk severities are researcher estimates using DREAD-like scoring
  (Damage, Reproducibility, Exploitability, Affected users, Discoverability),
  not a formal threat-model sign-off.
- Where a vault ADR and a repo engineering ADR overlap, the **protocol ADR**
  governs product/economics; the **engineering ADR** governs implementation.
  They are separate namespaces (`vault decisions/README.md:43`).
