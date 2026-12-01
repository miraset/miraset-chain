# ADR-0004: Fast-path finality in HotStuff-rs (2-chain commit at supermajority)

**Status**: Proposed. Owner decisions on the open questions recorded 2026-12-02
(§9); the record becomes Accepted when the owner signs off this revision. Until
then ADR-0003 (3-chain chained HotStuff) remains the authoritative consensus
decision and `lib/hotstuff_rs` must not be modified under this ADR. Numbered
ADR-0004 by owner decision 2026-12-02, overriding `docs/adr/README.md` pending
register recovery.
**Date**: 2026-12-02 (revision 2: corrections and owner decisions, same day)
**Author**: @daochild (researched with Copilot)
**Scope**: experimental devnet consensus (ADR-0003 Accepted; ADR-0016 Proposed).
**Requirement target**: PRD finality/latency targets to be approved under TODO 8.5.3;
this proposal does not assert a target, it offers a mechanism.
**Depends on**: `lib/hotstuff_rs` vendored patches (#1–#22, see
`lib/hotstuff_rs/MIRASET_PATCHES.md`); independent review gate TODO 8.5.2;
release gate TODO 8.5.4. Any change to the vendored library's `[lints]` needs the
owner's approval (MIRASET_PATCHES.md #6).

## 1. Question

Can miraset-chain reduce block-finality latency from the current 3-chain commit
(chained HotStuff) to a 2-chain fast path, without abandoning `hotstuff_rs` or
breaking the safety state work in 8.3.2/8.5.2?

This proposal records the design space, the chosen direction, and the tradeoffs.
It is not a port of Solana Alpenglow (see §2.1) and does not change ADR-0003's
choice of `hotstuff_rs` as the consensus engine.

## 2. Background and verified sources

### 2.1 Why not Alpenglow

Alpenglow (Anza, 2025–2026) replaces Solana's TowerBFT + PoH with **Votor**
(1-round finality at 80% stake / 2-round at 60%) and **Rotor** (single-layer
erasure-coded dissemination replacing Turbine). It targets ~150 ms finality on a
global ~1500-node permissionless network.

Votor is tightly coupled to Solana's slot/Turbine/PoH substrate, and its
1-round 80% path rests on a different fault model (20% Byzantine plus 20%
crashed), not on n = 3f + 1. Porting it into `hotstuff_rs` would amount to
writing a new consensus, contradicting ADR-0003's rationale ("pre-existing
verified implementations provide formal safety guarantees"). The relevant idea
for this stack — commit in two rounds instead of three — is present in the
HotStuff literature as **Fast-HotStuff**, which is the source this ADR follows.

Other Alpenglow features are not applicable to miraset-chain's current scope:
- Off-chain vote certificates / compact certificates: `hotstuff_rs` already
  aggregates votes into phase certificates (PCs, i.e. QCs); votes are not
  on-chain transactions in our ledger. No "free blockspace" gain.
- Rotor single-layer dissemination: targets hundreds–thousands of geographically
  spread validators. ADR-0016's permissioned committee is small; direct
  point-to-point delivery (already implemented with the Noise transport,
  `MIRASET:P2P:v3` network binding) is simpler and auditable.
- PoH removal: miraset-chain has no Proof-of-History.

### 2.2 Fast-HotStuff (authoritative source)

Jalalzai, Niu, Feng, Gai. **"Fast-HotStuff: A Fast and Robust BFT Protocol for
Blockchains."** arXiv:2010.11454 (v1 Oct 2020, v4 Oct 2023); published IEEE TDSC
2023 (DOI 10.1109/TDSC.2023.3308848). UBC / Blockchain@UBC.

Claims used in this proposal (from arXiv:2010.11454v4):

- Two-chain commit with responsiveness (vs HotStuff's three-chain). A replica
  commits a block at the end of the second round in the absence of failure,
  **provided** the primary proves its proposal extends the latest QC held by
  n − f replicas (the "proof of highQC", carried as an AggQC after a view
  change). §I, §V.
- Forking attack resistance: the proof-of-highQC requirement prevents a
  Byzantine primary from proposing a block that points to an older ancestor,
  which in chained HotStuff can override (orphan) honest blocks that were
  certified but not yet committed. §IV-B, Fig. 4. This is a **liveness and
  chain-quality** property; chained HotStuff is already safe without it.
- View change:
  - **Happy path** (no primary failure): linear — one authenticator sent and
    verified per rotation. §I, §V.
  - **Unhappy path** (primary failure): O(n²) authenticators transmitted, but
    **only two** authenticators verified per replica (vs O(n) verified in other
    two-chain responsive BFT protocols). §I, §V. This relies on BLS-style
    multi-message signature aggregation. With this stack's Ed25519 certificates
    (individual signatures, §2.3) an AggQC costs about 2q signature checks per
    replica (the q NewView signatures plus the highest PC).
- Block overhead from carrying the AggQC on view change: ~1.4% of a 1 MB block at
  n = 100, ~0.7% of a 2 MB block. §I, §VII.
- Resilience model unchanged from HotStuff: n = 3f + 1, at most f Byzantine,
  partial synchrony with bound Δ after GST. §II-A.
- Signature aggregation (AggSign) instead of threshold signatures; the paper
  reports comparable practical performance. §II-B, §VII.
- Safety and liveness proofs for basic and pipelined variants. §VI.

Related two-chain protocols considered as alternatives (§7): HotStuff-2
(Malkhi, Nayak 2023: two-chain, linear, leader waits Δ after a failed view)
and Jolteon / DiemBFT-v4 (Gelashvili et al. 2021: two-chain with timeout
certificates carrying the highest QC views).

### 2.3 Current state of `hotstuff_rs` in this repo

Evidence from the vendored `lib/hotstuff_rs` (0.4.0 + MIRASET patches #1–#22)
and existing ADRs:

- ADR-0003 (Accepted, 2026-11-07): chained HotStuff, 3-chain commit, O(n)
  messages, Ed25519 aggregate signatures, rotating primary per view.
  ADR-0003 §Consequences records the 3-chain commit latency as a known negative.
- The library has two operating modes (`src/hotstuff/types.rs` `Phase`):
  - **Pipelined mode** (`Phase::Generic`) for ordinary blocks. Commit rule
    (`src/block_tree/invariants.rs` `block_to_commit`): on seeing a Generic PC
    `justify` for block B₃, with B₃.justify certifying B₂ and B₂.justify
    certifying B₁, commit B₁ if `justify.view = B₃.justify.view + 1` and
    `B₃.justify.view = B₂.justify.view + 1` (three certified blocks in
    consecutive views). Lock rule (`pc_to_lock`): lock on `justify.block.justify`
    (the PC for B₂, a 2-chain lock). `extends_locked_pc_block` checks the lock
    within three ancestors, relying on that lock depth.
  - **Phased mode** (`Prepare`/`Precommit`/`Commit`/`Decide`) for
    validator-set-updating blocks only (`safe_pc` predicate 4).
- The quorum used by phase certificates and pacemaker timeout certificates
  alike is `ValidatorSet::quorum` (`src/types/validator_set.rs:157-170`):
  ⌊2·total_power / 3⌋ + 1. A second, unused `Certificate::quorum`
  (`src/types/signed_messages.rs:142-153`) computes the same but its doc says
  "ceil(2/3)"; it is removed or changed in step with D4.
- Certificates are a `SignatureSet` of individual Ed25519 signatures, each
  verified separately (`src/hotstuff/types.rs:160-186`,
  `src/pacemaker/types.rs:71-95`); there is no signature aggregation.
- `NewView` (`src/hotstuff/messages.rs:276-285`) is sent on **every** view
  entry (`src/hotstuff/implementation.rs:169-186`) to the next leader(s) and
  carries the sender's `highest_pc`; the receiver applies it with
  `block_tree.update` whenever it arrives (`:666-702`). The leader does not wait
  for NewViews: it proposes on its own `highest_pc` as soon as it enters the
  view (`:213-305`; upstream documents this at `messages.rs:264-274`).
  `NewView` is **not signed**; there is no signer purpose for it (patch #9
  `SignRequest`).
- Every validator broadcasts `AdvanceView` with its highest PC in every view
  (`src/pacemaker/implementation.rs:161-183`), and timeout votes are broadcast
  (`:112-131`). Message complexity per view is therefore already O(n²) in the
  vendored code, not the O(n) recorded in ADR-0003.
- TODO 8.3.1 (closed): the exact HotStuff variant and its safety/liveness
  contract are verified; vendored patches #1–#2 fix library defects (consumed
  `block_data` iterator, pacemaker `max_view_time` truncation). Fault-simulation
  evidence only; independent safety review is 8.5.2.
- TODO 8.3.2 / proposal-vote-safety-state.md: vote and lock safety state is
  persisted before signatures leave the node (patch #7); the signing guard keeps
  a durable **lock floor** (patch #11, §11) and refuses a phase vote whose
  `justify_view` is below it (`src/consensus/signing_guard.rs`
  `Authorization::BelowLock`). The lock floor is fed from `locked_pc.view`, so a
  change of the lock rule changes what the floor records.
- TODO 8.5.2 F2 (2026-11-12): `protocol.consensus_epoch_length` is a genesis
  parameter (default 1, `src/core/types.rs`). `MirasetNode::try_start` refuses a
  config that differs from the stored genesis (`src/node/runner.rs`). Any new
  consensus parameter introduced by this proposal is bound the same way.
- `tests/tcp_cluster.rs:7-11`: with n = 4 and one validator down, four
  consecutive live leaders never occur, so liveness tests run with n = 5. A
  2-chain rule needs three consecutive live leaders instead (see §6).
- `tests/e2e_validator.rs`, `tests/vote_safety_cluster.rs`: the existing safety
  suites assert `assert_no_conflicting_finality` across honest replicas after
  crashes, partitions, snapshot restores, and key isolation. These are the
  regression target; a fast-path implementation must keep them passing and add
  equivalent coverage for the new commit rule.

## 3. Decision

Adopt a **two-chain fast path with proof-of-highQC**, following Fast-HotStuff,
as a vendored extension of `lib/hotstuff_rs`, selected by genesis-bound
consensus parameters. Concretely:

**D1. Two-chain commit rule (pipelined mode).** On seeing a Generic PC
`justify` for block B₂ whose own justify certifies B₁, commit B₁ (and its
uncommitted ancestors) if `justify.view = B₂.justify.view + 1` — two certified
blocks in consecutive views. This replaces the three-block rule of
`block_to_commit` (§2.3) when the genesis selects the 2-chain rule (D4).
The rule relies on at most one certified block per view per validator set,
including views with two leaders during validator-set speculation
(`src/hotstuff/roles.rs:188-206`); the implementation slice tests that case.
Commits reached through a received NewView or a block-sync `highest_pc`
(`src/block_sync/client.rs:325-333`) remain safe, since the commit condition
is a fact about certificates.

**D2. Lock on the 1-chain.** Under the 2-chain rule a replica locks on the
highest PC it has seen (`pc_to_lock` returns `justify` itself for a Generic
PC, instead of `justify.block.justify`), and the voting rule of `safe_pc`
predicate 3 is checked against that lock. The lock is taken before the vote is
signed (`block_tree.update` runs first, `src/hotstuff/implementation.rs:430-466`).
The second clause of predicate 3 (`extends_locked_pc_block`) then matters only
when `pc.view ≤ locked_pc.view`, which in practice means the locked block
itself; its three-ancestor depth is no longer load-bearing.

**Safety rests on D1 + D2** (with `safe_pc` predicate 3 and the D5 lock floor
kept): every replica that voted for B₂ had locked the PC of B₁, so by
induction on views every later certified block extends B₁. D3 is a
**liveness** mechanism. Fast-HotStuff's vote rule relies on the AggQC instead
of a lock check; this ADR keeps both, so a defect in AggQC verification can
cost liveness, not safety.

**D3. Proof-of-highQC after a view change (AggQC).** Applies to proposals of
**new** blocks only; re-proposals of a validator-set-updating block
(`repropose_block`, whose justify is the parent's PC by construction) and
Nudges are exempt (D6). On the happy path (the leader's `highest_pc` is from
view − 1) the proposal carries a single PC, as today. Otherwise:
- **Leader wait.** A new leader state: instead of proposing on entering the
  view (§2.3), the leader collects signed NewViews until it holds a quorum,
  then proposes on the highest PC among them (after applying it). If the view
  deadline passes first, the view times out as today and no proposal is made;
  epoch-change views follow the same rule. Exact interaction with the
  pacemaker deadline is specified and tested in the implementation slice.
- **AggQC.** The proposal includes the quorum of signed NewViews, each binding
  `(network id, view, highest_pc.view, highest_pc.block)`, plus the highest PC.
  The quorum is counted in the validator set the proposal's justify is verified
  against (the committed set, or the previous set during speculation, as for
  PCs, `src/pacemaker/types.rs:50-58`). A replica verifies it and refuses to
  vote for a proposal whose justify is not the highest PC in it. With Ed25519
  this costs about 2q signature checks per replica (§2.2), bounded for the
  small ADR-0016 committee.
- `NewView` becomes signed through a new `SignRequest` purpose (extends patch
  #9), domain-separated from phase and timeout votes and the transport
  attestation; the miraset signing guard authorizes it like a timeout vote (no
  lock check, it signs no block). NewView is sent every view, so this is one
  extra signature per replica per view, unless the implementation signs only
  NewViews for views exited without a PC (decided in the slice, reviewed).
- `Proposal` (and therefore the wire format) gains an optional AggQC field.
  This is a breaking network change, like the `MIRASET:P2P:v3` change.
  The ~1.4% block overhead at n = 100 (paper) is an upper bound we will not
  approach.

**D4. Genesis parameters.** Two protocol parameters, part of the genesis hash
and checked by `MirasetNode::try_start` exactly like `consensus_epoch_length`
(8.5.2 F2):

- `consensus_commit_rule`: `three_chain` | `two_chain`. Absent means
  `three_chain`, so existing genesis files keep their hash and ADR-0003
  behaviour. New genesis files written by the node's tooling use `two_chain`.
- `fast_path_quorum` (working name): absent or `standard` means the current
  `ValidatorSet::quorum` formula (Mode A). An explicit value in basis points
  (Mode B) sets quorum = ⌊total_power · bps / 10 000⌋ + 1, capped at
  total_power; genesis validation requires 6667 ≤ bps ≤ 10 000 (validator sets
  change later, so the check is on the share, not on the genesis set). At
  10 000 the quorum is all power: one unresponsive validator halts the chain.
  For safety, phase certificates and AggQCs must use the same quorum (their
  intersection is the §5 argument). Timeout certificates sign only
  `(chain_id, view)` and carry no PC, so they play no part in safety; they use
  the same quorum for simplicity and view synchronization (one `quorum`
  function).

**D5. Preserve the 8.3.2 lock floor.** The signing guard's persisted lock floor
(patch #11) is checked in the 2-chain vote path exactly as in the 3-chain path:
a vote whose justify view is below the persisted lock is refused (`BelowLock`,
metric `reason="below_lock"`). Because D2 locks one block higher, the floor
advances earlier; that is the intended, stricter behaviour. The fast path
changes *when* a block commits and *which* PC is locked, not the rule that a
replica never signs below its lock.

**D6. Phased mode unchanged.** Validator-set-updating blocks keep the four-phase
path (`Prepare`/`Precommit`/`Commit`/`Decide`). They are rare, and shortening
that path needs its own proof argument. The 2-chain rule applies to `Generic`
PCs only; the interaction at the boundary (a Generic block extending a Decide
PC and vice versa) is covered by tests in the implementation slice. Nudges and
re-proposals of a validator-set-updating block (`repropose_block`) are exempt
from the D3 AggQC requirement, since their justify is not the highest PC by
construction; requiring it would stall validator-set updates.

**D7. No change to the external contract.** Transaction formats, fees, the
account model, the `/v1` API contract (8.4.3), admission semantics
("admission is not finality"), and the Noise transport handshake are
unchanged. The internal commit and lock rules, the signed NewView, the
proposal's AggQC field, and the two genesis parameters change.

## 4. 2-chain vs 3-chain comparison

| Dimension | 3-chain (current, chained HotStuff) | 2-chain fast path (Fast-HotStuff-style) |
|---|---|---|
| Certified blocks in consecutive views to commit | 3 (`block_to_commit`, §2.3) | 2 (D1) |
| Lock | PC of the parent of the newest certified block | Highest PC (D2) |
| Responsiveness | Yes | Yes — *only because* of the proof-of-highQC (D3) |
| Forking (orphaning) resistance | No: a Byzantine primary can extend an older ancestor and orphan certified honest blocks (Fast-HotStuff §IV-B, Fig. 4) | Yes: proof-of-highQC forces the primary to extend the highest PC of a quorum |
| Messages per view (vendored code) | O(n²): `AdvanceView` and timeout votes are broadcast (§2.3) | Same |
| View change after a failed view | Leader proposes at once on its own highest PC | Leader waits for a quorum of signed NewViews; ≈ 2q Ed25519 checks per replica (D3) |
| Block / proposal overhead | None beyond the PC | AggQC after a failed view only |
| Wire format | Current | Signed NewView; optional AggQC in Proposal (breaking) |
| Safety invariants in this repo | Lock floor (patch #11), vote-before-send (patch #7) | Same invariants (D5) |
| Resilience (Mode A) | f < n/3 Byzantine, up to f unresponsive | Same |
| Resilience (Mode B, quorum q) | n/a | Byzantine < 2q − n (larger); unresponsive ≤ n − q (smaller), see §5 |
| Implementation surface | Current `hotstuff_rs` | Vendored patch: commit, lock, NewView signing, AggQC, quorum parameter |

The latency win is one round (one propose-vote cycle) per commit. With the
devnet's sub-second views (e.g. 350 ms in `test_four_validator_fault_bound...`,
1 s default in WAN runs), a block commits one view earlier. The exact finality
target is gated by 8.5.3; this proposal provides the mechanism, not the number.

## 5. Threshold tradeoffs

Let total power be n, the certificate quorum q, b the Byzantine power and u the
power of replicas that do not respond (crashed, partitioned, or Byzantine and
silent).

**Safety.** Two certificates for conflicting blocks at the same height/view
overlap in at least 2q − n power; safety holds while every overlap contains an
honest replica: **b < 2q − n**.

**Liveness.** After GST a certificate forms only if the responsive honest power
reaches q: **u ≤ n − q**.

With n = 3f + 1 and the standard quorum q = 2f + 1: b < f + 1 and u ≤ f, the
usual BFT bounds (Mode A).

| Quorum q (share of n) | Safety: Byzantine power below | Liveness: unresponsive power at most | Commit rounds | Mode |
|---|---|---|---|---|
| ⌊2n/3⌋ + 1 (≈67%) | ≈ n/3 | ≈ n/3 | 2 | A (default) |
| 0.80 n | 0.60 n | 0.20 n | 2 | B |
| 0.90 n | 0.80 n | 0.10 n | 2 | B |

Under Fast-HotStuff a higher quorum **does not reduce the number of rounds**;
it trades liveness for a larger safety margin. A 1-round optimistic commit
(Zyzzyva/SBFT, Votor's 80% path) is a different protocol with a different
fault model and is out of scope of this ADR (§7 Alt 4).

**Recommendation.** Mode A is the default. Mode B is a genesis choice for a
committee that prefers halting to the risk of more than n/3 Byzantine power;
it must not be chosen without an owner decision recorded here. Mode B halts
when more than n − q power is unavailable, which makes the 8.5.2 F1 restore
policy ("fail closed under > f restored validators") stall earlier;
`docs/devnet.md` documents that combination.

## 6. Consequences

### Positive
- One fewer round to finality on the happy path with no resilience loss (Mode A).
- Resistance to the forking (orphaning) attack that chained HotStuff currently
  lacks — relevant once rewards are tied to block proposal (ADR-0016 / PoCC
  reward split, vault ADR-0004). This is a liveness/chain-quality gain, not a
  safety fix.
- A genesis-bound quorum for committees that want a larger safety margin,
  without another consensus rewrite.

### Negative
- New code in the vendored `lib/hotstuff_rs`. The library is already patched
  (#1–#22); this adds a non-trivial commit/lock-rule change, a new signed
  message and a proposal field, with correctness arguments to maintain on every
  upstream re-vendor. MIRASET_PATCHES.md grows.
- Breaking wire change (signed NewView, AggQC field): all validators of a
  network must run the same version; existing devnets are re-genesised, as with
  the network-id change.
- Existing tests that assert the 3-chain commit rule (`tests/e2e_validator.rs`
  heartbeat walk, `tests/tcp_cluster.rs` liveness shape) must run under both
  rules or be rewritten against the selected one.
- `tests/tcp_cluster.rs:7-11`: under a 2-chain rule three consecutive live
  leaders suffice, so n = 4 with one validator down can make progress. That
  changes what "degraded" scenarios look like; re-derive the test matrix.

### Risks and mitigations
- **Risk**: A two-chain responsive protocol is correctness-sensitive; the
  proof-of-highQC and the 1-chain lock are load-bearing. A buggy implementation
  can lose safety (commit conflicting blocks) or liveness (stall on a missing
  proof).
  **Mitigation**: implement from the Fast-HotStuff §V/§VI rules, not from
  scratch; run the existing fault/partition suites under both commit rules on
  the same delivery schedules and assert `assert_no_conflicting_finality`; add
  unit tests for `block_to_commit`/`pc_to_lock`/AggQC verification against the
  paper's cases, including the forking attack of Fig. 4; require independent
  review (8.5.2 pattern) before any non-devnet activation; keep Mode A default.
- **Risk**: The signing guard lock floor (8.3.2 §11) interacts with the new
  lock rule in ways the existing tests do not cover.
  **Mitigation**: D5 makes the invariant explicit; add a test that restores a
  validator below its lock under the 2-chain rule and asserts refusal
  (`BelowLock`) and eventual agreement, mirroring `tests/vote_safety_cluster.rs`
  T3/T4.
- **Risk**: Signing NewView creates a new signature purpose that must not be
  confusable with phase/timeout votes or the transport attestation.
  **Mitigation**: dedicated `SignRequest` variant with its own domain/length,
  golden-bytes test as for patch #14.
- **Risk**: Mode B chosen by accident, or validators disagree on the rule.
  **Mitigation**: genesis-bound parameters with `MirasetNode::try_start`
  refusal on mismatch; validation rejects a quorum below standard; default is
  Mode A; `docs/devnet.md` documents the F1 interaction.
- **Risk**: Public/private boundary and PoCC scope (vault
  `product/development/decisions/0001-...`). This is a chain-engineering
  change, not a protocol/economics change; it must not be presented as a PoCC
  or reward change.
  **Mitigation**: scope explicitly limited to the consensus commit rule;
  reward/accounting sources (`protocol/REWARDS.md`, vault ADR-0004) are not
  touched.

## 7. Alternatives considered

**Alt 1: Do nothing; keep 3-chain.** Safe, no new code, no new proofs to
maintain. Cost: the known latency negative in ADR-0003 remains; orphaning
exposure remains. Remains available per network: `consensus_commit_rule =
three_chain`.

**Alt 2: Port Alpenglow's Votor.** Rejected (§2.1): a different consensus
family and fault model, coupled to Solana's substrate, and would void
ADR-0003's "verified implementation" rationale.

**Alt 3: Switch engines (Tendermint, a DiemBFT implementation).** Rejected:
another engine swap, same ADR-0003 problem, and no better latency than the
2-chain rule inside `hotstuff_rs`.

**Alt 4: Optimistic 1-round commit (Zyzzyva/SBFT/Votor-style).** Rejected for
this ADR: a different protocol and fault model; it loses liveness under any
non-response without a fallback path. Not provided by Mode B.

**Alt 5: HotStuff-2 rule inside `hotstuff_rs`.** Two-chain, linear, no AggQC
and no wire-format change; after a failed view the leader waits Δ for NewViews
before proposing. Smaller patch, but not responsive after a leader failure and
no orphaning resistance. Considered and not chosen (owner decision 2026-12-02).

**Alt 6: Jolteon / DiemBFT-v4 rule inside `hotstuff_rs`.** Two-chain with
timeout certificates carrying the highest QC views; production-proven.
Similar size and wire impact to D3; not chosen in favour of the source this
ADR already follows.

## 8. Open questions (answered 2026-12-02, see §9)

1. Mode A as default, or 8.5.3 first? — Correct the ADR, then accept; Mode A
   default.
2. Genesis parameter for the quorum? — Add `fast_path_quorum` now (D4), Mode B
   off by default.
3. Library change vs. wrapper? — Library change (a wrapper cannot change the
   commit rule); recorded in MIRASET_PATCHES.md.
4. Forking-attack framing? — Liveness/chain-quality gain, not a safety fix
   (§2.2, §6).

## 9. Approval record

- 2026-12-02: numbered ADR-0004 by owner decision (overriding the
  `docs/adr/README.md` hold on numbering until register recovery).
- 2026-12-02, owner decisions:
  1. Correct the ADR, then accept it (status stays Proposed until sign-off of
     this revision).
  2. Mechanism: Fast-HotStuff as written (proof-of-highQC / AggQC), not
     HotStuff-2 or Jolteon (§7 Alt 5, Alt 6).
  3. Add the genesis-bound `fast_path_quorum` now; Mode A default (D4).
  4. Phased mode (validator-set updates) unchanged (D6).
- 2026-12-02, revision 2 corrections: §5 threshold table (a 4f + 1 quorum
  exceeds n = 3f + 1) and Mode B bounds; D1 commit rule (a QC for B_{v+1}, not
  B_{v+2}, commits B_v); added the lock-rule change (D2), the signed NewView and
  wire change (D3), phased-mode scope (D6); forking resistance reframed as
  liveness; patch range updated to #1–#22.
- 2026-12-02, independent review of revision 2 (architect agent, read-only):
  D1 + D2 confirmed safe and §5 bounds confirmed. Findings applied:
  HIGH — D3 exempts re-proposals and Nudges (would stall validator-set
  updates); leader wait for NewViews specified (none exists today); "two
  authenticators" corrected for Ed25519 (≈ 2q checks). MEDIUM — NewView timing
  and per-view signing cost; O(n²) messages already today (ADR-0003's O(n)
  does not match the code); AggQC validator set and two-leader views; bps
  validation independent of the genesis set; safety rests on D1 + D2, D3 is
  liveness. LOW — second `Certificate::quorum`; TC quorum rationale;
  `extends_locked_pc_block` depth wording.
- Pending: owner sign-off of revision 2 → status Accepted; then implementation
  under a TODO item with independent review before activation.
