# Engineering ADR register

Protocol ADRs in the external vault use a separate numbering namespace.

## Registered Engineering ADRs

| ADR | Title | Status | Date |
|-----|-------|--------|------|
| [0003](0003-hotstuff-rs-consensus-engine.md) | HotStuff-rs as MIRASET L1 Consensus Engine and Hexagonal Architecture | accepted | 2026-11-07 |
| [0004](0004-fast-path-finality.md) | Fast-path finality in HotStuff-rs (2-chain commit at supermajority) | proposed | 2026-12-02 |

*Note: ADR-0001 (Prompts outside signed/durable chain state) and ADR-0002 (Candidate execution, atomic durable commit, validated replay) were established in foundational baseline requirements.*

## Pending engineering proposals

The [architecture proposal](../../ARCHITECTURE.md) records:

- Hexagonal workspace and single-owner bounded orchestration.
- Durable commit/recovery adapter contract and canonical encoding evaluation.
- Exact experimental HotStuff variant and safety-state persistence.
- Authorized committee activation and authenticated bounded node interfaces.

Design proposals:

- [Vote safety state persistence](proposal-vote-safety-state.md) (TODO 8.3.2, PRD R07) —
  design approved by the project owner 2026-11-09 (§10); implementation in progress. Not a
  numbered ADR until the register is recovered.
- [Bounded epoch finalization](proposal-bounded-epoch-finalization.md) (2026-12-22):
  settle an epoch over several blocks behind the next one and delete settled records. Option A
  approved by the project owner 2026-12-22; implemented.
- [Validator key custody](proposal-validator-key-custody.md) (TODO 8.3.4, PRD R12): decisions
  1–4 approved 2026-11-09; D1–D5 implemented for one host (§9–§11). A cross-host signer depends
  on 8.4.1.
- [Authenticated validator transport](proposal-transport-identity.md) (TODO 8.4.1, PRD R09):
  approved 2026-11-12 (§10), implemented.
- [Transport striping](proposal-transport-striping.md) (TODO 8.4.6): approved 2026-11-28 (§8),
  amends the transport proposal's T5/T6; implementation pending.
- [Network binding](proposal-network-binding.md) (TODO 8.5.1 follow-up): approved
  2026-11-29 (§10: network id, salt required, now, transport included); implemented (§11),
  including the `MIRASET:P2P:v3` prologue.
  Signatures and the Noise handshake bind a network id (chain id, salt, validators, genesis
  state) instead of the numeric chain id.
- [Post-quantum signatures](proposal-post-quantum-signatures.md): proposed 2026-12-03.
  Phase 1 (crypto-agile tagged keys and signatures, hash addresses, `hotstuff_rs` identity)
  is engineering-only. Phase 2 (hybrid Ed25519 + ML-DSA-65) needs a vault protocol ADR
  amending 0008: vault ADR-0018, Accepted 2026-12-05. Implemented: app layer 2026-12-05
  (§10), fees and witness retention (§11, vault ADR-0019), hybrid validators (§12),
  certificate retention (§13, vault ADR-0020), fuzzing, vectors and CI (§14). §15 records the
  outcome, the remaining release gate (fee values, 8.5.3 re-measurement, first green CI run,
  `RotateKey`, review) and the procedure for future algorithm changes. Research:
  `docs/architecture-research/post-quantum-migration.md`.
- ADR-0004 ([fast-path finality](0004-fast-path-finality.md)) was numbered by owner
  decision 2026-12-02, overriding the hold above pending register recovery; it
  remains **proposed** (not Accepted) and ADR-0003 stays authoritative.

Do not assign an engineering number until the original register is recovered
and the next unused number is verified. Do not write synthetic Accepted records
or overwrite ADR-0001/0002.

## Lifecycle

Use `NNNN-short-slug.md` once numbering is verified. Include status, context,
verified sources, decision, alternatives, consequences and approval record.
Proposed records become Accepted only through the required approval gate.
Successors explicitly link to the superseded decision; preserve original
accepted history rather than silently rewriting it.
