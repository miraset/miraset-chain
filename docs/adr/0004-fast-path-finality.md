# ADR-0004: Fast-path finality in HotStuff-rs (2-chain commit at supermajority)

**Status**: Proposed (not yet Accepted). Numbered ADR-0004 by owner decision
2026-12-02, overriding `docs/adr/README.md:40-42` pending register recovery.
Becomes Accepted only through the required approval gate; until then ADR-0003
(3-chain chained HotStuff) remains the authoritative consensus decision and
`lib/hotstuff_rs` must not be modified under this ADR.
**Date**: 2026-12-02
**Author**: @daochild (researched with Copilot)
**Scope**: experimental devnet consensus (ADR-0003 Accepted; ADR-0016 Proposed).
**Requirement target**: PRD finality/latency targets to be approved under TODO 8.5.3;
this proposal does not assert a target, it offers a mechanism.
**Depends on**: `lib/hotstuff_rs` vendored patches (#1–#17, see
`lib/hotstuff_rs/MIRASET_PATCHES.md`); independent review gate TODO 8.5.2;
release gate TODO 8.5.4. Any change to the vendored library's `[lints]` needs the
owner's approval (MIRASET_PATCHES.md #6).

## 1. Question

Can miraset-chain reduce block-finality latency from the current 3-chain commit
(chained HotStuff) to a 2-chain fast path at a supermajority threshold, without
abandoning `hotstuff_rs` or breaking the safety state work in 8.3.2/8.5.2?

This proposal records the design space, the chosen direction, and the tradeoffs.
It is not a port of Solana Alpenglow (see §2.1) and does not change ADR-0003's
choice of `hotstuff_rs` as the consensus engine.

## 2. Background and verified sources

### 2.1 Why not Alpenglow

Alpenglow (Anza, 2025–2026) replaces Solana's TowerBFT + PoH with **Votor**
(1-round finality at 80% stake / 2-round at 60%) and **Rotor** (single-layer
erasure-coded dissemination replacing Turbine). It targets ~150 ms finality on a
global ~1500-node permissionless network.

Votor is tightly coupled to Solana's slot/Turbine/PoH substrate. Porting it into
`hotstuff_rs` would amount to writing a new consensus, contradicting ADR-0003's
rationale ("pre-existing verified implementations provide formal safety
guarantees"). The relevant idea — commit in fewer rounds under a higher quorum —
is already present in the HotStuff literature as **Fast-HotStuff**, which is the
correct source for this stack.

Other Alpenglow features are not applicable to miraset-chain's current scope:
- Off-chain vote certificates / compact certificates: `hotstuff_rs` already
  aggregates votes into quorum certificates; votes are not on-chain transactions
  in our ledger. No "free blockspace" gain.
- Rotor single-layer dissemination: targets hundreds–thousands of geographically
  spread validators. ADR-0016's permissioned committee is small; direct
  point-to-point delivery (already implemented with the Noise transport,
  `MIRASET:P2P:v3` network binding) is simpler and auditable.
- PoH removal: miraset-chain has no Proof-of-History.

### 2.2 Fast-HotStuff (authoritative source)

Jalalzai, Niu, Feng, Gai. **"Fast-HotStuff: A Fast and Robust BFT Protocol for
Blockchains."** arXiv:2010.11454 (v1 Oct 2020, v4 Oct 2023); published IEEE TDSC
2023 (DOI 10.1109/TDSC.2023.3308848). UBC / Blockchain@UBC.

Verified claims used in this proposal (from arXiv:2010.11454v4):

- Two-chain commit with responsiveness (vs HotStuff's three-chain). A replica
  commits a block at the end of the second round in the absence of failure,
  **provided** the primary proves its proposal extends the latest QC held by the
  majority of replicas (the "proof of highQC"). §I, §V.
- Forking attack resistance: the proof-of-highQC requirement prevents a
  Byzantine primary from proposing a block that points to an older ancestor,
  which in chained HotStuff can override honest blocks and break the
  two-direct-chain commit rule. §IV-B, Fig. 4.
- View change:
  - **Happy path** (no primary failure): linear — one authenticator sent and
    verified per rotation. §I, §V.
  - **Unhappy path** (primary failure): O(n²) authenticators transmitted, but
    **only two** authenticators verified per replica (vs O(n) verified in other
    two-chain responsive BFT protocols). §I, §V.
- Block overhead from carrying the AggQC on view change: ~1.4% of a 1 MB block at
  n = 100, ~0.7% of a 2 MB block. §I, §VII.
- Resilience model unchanged from HotStuff: n = 3f + 1, at most f Byzantine,
  partial synchrony with bound Δ after GST. §II-A.
- Signature aggregation (AggSign) instead of threshold signatures; the paper
  reports comparable practical performance. §II-B, §VII.
- Safety and liveness proofs for basic and pipelined variants. §VI.

### 2.3 Current state of `hotstuff_rs` in this repo

Evidence from the vendored `lib/hotstuff_rs` (0.4.0 + MIRASET patches) and
existing ADRs:

- ADR-0003 (Accepted, 2026-11-07): chained HotStuff, 3-chain commit, O(n)
  messages, Ed25519 threshold/aggregate signatures, rotating primary per view.
  ADR-0003 §Consequences records the 3-chain commit latency as a known negative.
- TODO 8.3.1 (closed): the exact HotStuff variant and its safety/liveness
  contract are verified; vendored patches #1–#2 fix library defects (consumed
  `block_data` iterator, pacemaker `max_view_time` truncation). Fault-simulation
  evidence only; independent safety review is 8.5.2.
- TODO 8.3.2 / proposal-vote-safety-state.md: vote and lock safety state is
  persisted before signatures leave the node; the signing guard keeps a durable
  **lock floor** (vendored patch #11, §11). Any fast-path change must preserve
  this invariant: a replica must not be able to vote below its persisted lock.
- TODO 8.5.2 F2 (2026-11-12): `protocol.consensus_epoch_length` is a genesis
  parameter (default 1). `MirasetNode::try_start` refuses a config that differs
  from the stored genesis. Any new consensus parameter introduced by this
  proposal must be bound to the genesis commitment the same way.
- `tests/tcp_cluster.rs:7-11`: with n = 4 and one validator down, four
  consecutive live leaders never occur, so liveness tests run with n = 5. A
  fast-path threshold change interacts with this test shape (see §6).
- `tests/e2e_validator.rs`, `tests/vote_safety_cluster.rs`: the existing safety
  suites assert `assert_no_conflicting_finality` across honest replicas after
  crashes, partitions, snapshot restores, and key isolation. These are the
  regression target; a fast-path implementation must keep them passing and add
  equivalent coverage for the new commit rule.

## 3. Decision (proposed)

Adopt a **two-chain fast path with proof-of-highQC**, modelled on Fast-HotStuff,
as a vendored extension of `lib/hotstuff_rs`, gated by a genesis-bound consensus
parameter. Concretely:

**D1. Two-chain commit rule.** A block B_v is committed when a replica sees a
one-direct chain B_{v+1} built on B_v, followed by a QC for a block B_{v+2} that
extends B_{v+1} (the second "chain" may be the QC, not necessarily a direct
parent link — matching Fast-HotStuff §V). This replaces the current rule
("three blocks in consecutive views extended by a fourth", per ADR-0003 and
`tests/e2e_validator.rs` heartbeat commit-walk).

**D2. Proof-of-highQC in every proposal.** The primary must include, in each
proposal, proof that the QC it extends is the highest QC held by a majority of
replicas, or higher. A replica rejects (and does not vote for) any proposal
whose proof is missing or stale. This is the mechanism that makes two-chain
commit responsive and forking-resistant (Fast-HotStuff §V).

**D3. AggQC on view change only.** On the happy path the proposal carries a
single QC (as today). On view change (unhappy path), the new primary aggregates
n − f NEWVIEW messages into an **AggQC** and includes it in the first proposal;
verification per replica is reduced to two authenticators
(Fast-HotStuff §V-A). For miraset-chain's small committee (ADR-0016) the
transmitted O(n²) authenticators are bounded and acceptable; the block overhead
figure (~1.4% at n = 100) is an upper bound we will not approach.

**D4. Supermajority threshold as a genesis parameter.** Introduce
`protocol.fast_path_quorum` (working name), bound to the genesis commitment
exactly like `consensus_epoch_length` (8.5.2 F2). Two modes:

- **Mode A — standard fast path (Fast-HotStuff parity):** quorum n − f = 2f + 1
  (the usual 2/3 supermajority). Commit in 2 rounds. Same resilience as today
  (f < n/3 Byzantine). This is the default and the safest option; it is a pure
  latency win with no resilience loss.
- **Mode B — optimistic fast path (higher threshold):** quorum n − f' with
  f' < f (e.g., 80% or 90% of stake). Commit in 2 rounds (or, with a Zyzzyva-
  style optimistic path, 1 round when all n respond). Trades availability for
  latency: liveness requires more than n − (n − f') = f' responsive stake, i.e.
  a stricter availability assumption than the standard f bound. Mode B is
  **not** the default and is documented as an optimistic mode that loses
  liveness under heavier unavailability.

**D5. Preserve the 8.3.2 lock floor.** The signing guard's persisted lock floor
(vendored patch #11) must be checked in the fast-path vote path exactly as in
the 3-chain path: a vote whose justify view is below the persisted lock is
refused (`BelowLock`, metric `reason="below_lock"`). The fast path changes
*when* a block commits, not *what* a replica may sign.

**D6. No change to the external contract.** Transaction formats, fees, the
account model, the `/v1` API contract (8.4.3), admission semantics
("admission is not finality"), and the Noise transport are unchanged. Only the
internal commit rule and the proposal payload (the proof-of-highQC / AggQC
field) change.

## 4. 2-chain vs 3-chain comparison

| Dimension | 3-chain (current, chained HotStuff) | 2-chain fast path (proposed, Fast-HotStuff-style) |
|---|---|---|
| Rounds to commit (happy path, no failure) | 3 consecutive views + 1 extending block (ADR-0003) | 2 rounds (Fast-HotStuff §V) |
| Responsiveness | Yes (commits at wire speed δ after GST) | Yes — *only because* the proof-of-highQC removes the need to wait on Δ (Fast-HotStuff §V) |
| Forking resistance | Vulnerable to forking attack: a Byzantine primary can extend an older ancestor and override honest blocks, breaking the two-direct-chain (Fast-HotStuff §IV-B, Fig. 4) | Resistant: proof-of-highQC forces the primary to extend the majority's latest QC (Fast-HotStuff §V) |
| View-change cost (happy path) | Linear (1 authenticator) | Linear (1 authenticator) — same |
| View-change cost (unhappy path) | Linear (threshold sig; HotStuff's design goal) | O(n²) transmitted, 2 authenticators verified per replica (Fast-HotStuff §I, §V) |
| Block overhead | None beyond the QC | AggQC on view change only: ~1.4% of 1 MB at n = 100 (Fast-HotStuff §I); lower for small n |
| Safety invariant in this repo | Lock floor (patch #11), vote-before-send (patch #7) | Same invariants preserved (D5) |
| Resilience (standard mode A) | f < n/3 Byzantine | f < n/3 Byzantine — unchanged |
| Resilience (optimistic mode B) | n/a | f < n/3 Byzantine for safety; liveness requires > f' responsive (stricter) |
| Implementation surface | Current `hotstuff_rs` | Vendored extension + proposal payload field + genesis parameter |

The latency win in Mode A is one round (one propose-vote cycle). With the
devnet's sub-second views (e.g. 350 ms in `test_four_validator_fault_bound...`,
1 s default in WAN runs), one round is the difference between a ~3-view commit
and a ~2-view commit. The exact finality target is gated by 8.5.3; this proposal
provides the mechanism, not the number.

## 5. Threshold tradeoffs

Let n = 3f + 1 total stake, f the Byzantine bound, q the commit quorum.

**Safety floor.** Two conflicting QCs for the same view require at least
n − q + 1 stake to overlap both quorums; for no honest replica to have
double-voted, the quorums must be disjoint, so safety requires
2(n − q) < n − f, i.e. q > (n + f) / 2. With f < n/3 this gives q > 2n/3. Both
modes above satisfy this.

**Liveness floor (standard).** To form a QC under partial synchrony, at least
q responsive stake is needed after GST. Standard BFT sets q = n − f = 2f + 1 so
that up to f offline (on top of f Byzantine) still permits progress. This is
Mode A.

**Liveness cost of a higher quorum (Mode B).** If q = n − f' with f' < f, then
liveness requires more than f' stake offline-and-Byzantine combined to fail.
Equivalently, the protocol stops making progress earlier as unavailability
grows. The benefit is that a single round can certify under optimistic
conditions (à la Zyzzyva/SBFT), shaving another round when the network is
healthy and participation is very high.

| Quorum q | Byzantine tolerance (safety) | Offline tolerance (liveness) | Fast-path rounds | Mode |
|---|---|---|---|---|
| 2f + 1 (≈67%) | f < n/3 | up to f | 2 | A (default) |
| 4f + 1 (≈80%, Alpenglow's Votor single-round threshold scaled to n=3f+1) | f < n/3 | up to f − (f'−f) — stricter | 2 (or 1 optimistic) | B |
| 5f + 1 (≈90%) | f < n/3 | stricter still | 2 (or 1 optimistic) | B |

**Recommendation.** Ship Mode A as the default. Do not enable Mode B until
8.5.3 has measured that the standard fast path's 2-round latency is still
insufficient for the approved target, and only then with an explicit owner
decision recorded here. Mode B's availability assumption is incompatible with
the "fail closed under > f restored validators" decision in 8.5.2 F1 and should
not be enabled in the same deployment.

## 6. Consequences

### Positive
- One fewer round to finality on the happy path with no resilience loss (Mode A).
- Forking-attack resistance that chained HotStuff currently lacks
  (Fast-HotStuff §IV-B) — relevant once rewards are tied to block proposal
  (ADR-0016 / PoCC reward split, vault ADR-0004).
- A genesis-bound knob to choose an optimistic threshold later without another
  consensus rewrite.

### Negative
- New code in the vendored `lib/hotstuff_rs`. The library is already patched
  (#1–#17); this adds a non-trivial commit-rule change with its own correctness
  proofs to maintain on every upstream re-vendor. MIRASET_PATCHES.md grows.
- View-change verification changes shape (AggQC, 2 authenticators). Existing
  tests that assert the 3-chain commit rule (`tests/e2e_validator.rs` heartbeat
  walk, `tests/tcp_cluster.rs` liveness shape) must be rewritten against the
  new rule.
- The `tests/tcp_cluster.rs:7-11` liveness note (n = 5 to get four consecutive
  live leaders) changes meaning: under a 2-chain rule the required run of live
  leaders is shorter, which may allow n = 4 tests to exercise progress — but
  also changes what "degraded" scenarios look like. Re-derive the test matrix.

### Risks and mitigations
- **Risk**: A two-chain responsive protocol is correctness-sensitive; the
  proof-of-highQC is the load-bearing mechanism. A buggy implementation can
  lose safety (commit conflicting blocks) or liveness (stall on a missing
  proof).
  **Mitigation**: implement behind the Fast-HotStuff §VI proofs, not from
  scratch; add a differential/fault test that runs the 2-chain rule against the
  3-chain rule on the same delivery schedules and asserts identical
  `assert_no_conflicting_finality`; require independent review (8.5.2) before
  any non-devnet activation; keep Mode A default.
- **Risk**: The signing guard lock floor (8.3.2 §11) interacts with the new
  commit rule in ways the existing tests do not cover.
  **Mitigation**: D5 makes the invariant explicit; add a test that restores a
  validator below its lock under the 2-chain rule and asserts refusal
  (`BelowLock`) and eventual agreement, mirroring `tests/vote_safety_cluster.rs`
  T3/T4.
- **Risk**: Mode B enabled by accident in a deployment that also has the 8.5.2
  F1 "fail closed" restore policy.
  **Mitigation**: genesis-bound parameter with a `MirasetNode::try_start`
  refusal on mismatch (same pattern as `consensus_epoch_length`); default is
  Mode A; document the incompatibility in `docs/devnet.md`.
- **Risk**: Public/private boundary and PoCC scope (vault
  `product/development/decisions/0001-...`). This is a chain-engineering
  change, not a protocol/economics change; it must not be presented as a PoCC
  or reward change.
  **Mitigation**: scope explicitly limited to the consensus commit rule;
  reward/accounting sources (`protocol/REWARDS.md`, ADR-0004) are not touched.

## 7. Alternatives considered

**Alt 1: Do nothing; keep 3-chain.** Safe, no new code, no new proofs to
maintain. Cost: the known latency negative in ADR-0003 remains; forking-attack
exposure remains. Rejected as the proposal's purpose is to close exactly that
gap, but this remains the fallback if 8.5.2 review or 8.5.3 measurement says the
gain is not worth the surface.

**Alt 2: Port Alpenglow's Votor.** Rejected (§2.1): it is a different consensus
family, coupled to Solana's substrate, and would void ADR-0003's "verified
implementation" rationale. Votor's 1-round/2-round idea is captured in spirit by
Mode B without porting Votor.

**Alt 3: Switch to a two-chain BFT with threshold signatures (e.g., Tendermint
2/3, DiemBFT variant).** Rejected: another engine swap, same ADR-0003 problem,
and no better latency than Fast-HotStuff Mode A.

**Alt 4: Optimistic 1-round commit only (Zyzzyva/SBFT) without a 2-round
fallback.** Rejected as the sole mechanism: it loses liveness under any
non-response, which is incompatible with the partial-synchrony / fail-closed
posture in 8.3.2/8.5.2. Kept as an option under Mode B with the 2-round
fallback.

## 8. Open questions for the owner

1. Approve Mode A as the default commit rule, or require 8.5.3 to first
   establish that the 3-chain latency is actually a problem on the target
   workload?
2. Approve the genesis parameter `protocol.fast_path_quorum` (and its
   binding to the genesis hash, 8.5.2 F2 pattern), or keep the quorum
   hard-coded to 2f + 1 for now and defer Mode B entirely?
3. Approve extending the vendored `lib/hotstuff_rs` with this commit rule
   (expanding MIRASET_PATCHES.md), or require it to live in a wrapper/adapter
   outside the library? (A wrapper cannot change the commit rule, so this is
   really "approve the library change vs. do not do the proposal".)
4. Accept the forking-attack-resistance framing as a safety improvement worth
   its own justification, or treat it as out of scope and keep the proposal
   purely about latency?

## 9. Approval record

Numbered ADR-0004 by owner decision 2026-12-02 (overriding the
`docs/adr/README.md:40-42` hold on numbering until register recovery). Proposed
status retained. Becomes Accepted only through the required approval gate; until
then ADR-0003 (3-chain chained HotStuff) remains authoritative and
`lib/hotstuff_rs` must not be modified under this ADR.
