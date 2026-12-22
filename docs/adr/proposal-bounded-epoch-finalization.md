# Proposal: bounded epoch finalization and deletion of finalized records

**Status:** Proposed. Nothing here is implemented; it changes consensus rules and state format.
**Date:** 2026-12-22
**Decider:** project owner. If accepted, a protocol ADR in the vault should record it, because it
touches vault ADR-0003 (60-minute epoch, batched settlement) and SOW §8.
**Line numbers:** as of commit 74dd91b.

## Problem

### 1. One block settles the whole epoch

`apply_epoch_rollover` (`src/app/chain_app/execution.rs:722`) settles every submitted job and
refunds every open escrow of the epoch in the block that carries the close. The work grows with
the epoch; the time for a block does not (`max_view_time`, 2 s, not a CLI option).

| Measurement | Result |
|---|---|
| One node, commit e2c35ff, 21,399 receipts | the close took 2.68 s to build; one view timed out, commits paused about 5 s, then the chain recovered |
| Execution only (release test harness, Redb, i7-10870H without SHA-NI), 21,399 jobs, e2c35ff | about 0.75 s, plus 0.22 s to store 90 MB of state updates |
| The same harness after commit 74dd91b | about 0.62 s, plus 0.03 s to store 4 MB |

The harness leaves out the rest of the node, so its times are a lower bound. The faster code moves
the limit but does not remove it: every job record is read, parsed and hashed into the state
commitment. At the planned 74 receipts/s an hour has about 266,000 receipts, which is about 8 s in
the harness if the cost stays linear (an extrapolation, not a measurement).

### 2. What happens when a close always exceeds the view time

From the code, for five equal validators; not reproduced on a multi-validator network. The steps
assume the default `consensus_epoch_length = 1` (a genesis parameter, 1 to 10), where every view is
an epoch-change view; longer pacemaker epochs are treated after them. A pacemaker epoch is a group
of views and has nothing to do with the settlement epoch.

1. The leader builds inside `enter_view` on the consensus thread
   (`lib/hotstuff_rs/src/hotstuff/implementation.rs:270`), so its proposal leaves only after the
   build.
2. After 2 s the other four broadcast timeout votes (`lib/hotstuff_rs/src/pacemaker/implementation.rs:105-143`).
   Four of five is a quorum, so they form a timeout certificate and enter the next view without
   the leader.
3. The late proposal belongs to an old view and is dropped
   (`lib/hotstuff_rs/src/networking/receiving.rs:146,188`).
4. The close is **not evicted**. The leader's trial succeeded, so the pool keeps the transaction
   (`src/mempool/pool.rs:448`); only failed candidates are evicted. It leaves the pool on commit
   or after the 15-minute time to live (`src/mempool/pool.rs:55,435`).
5. That leader repeats this in each of its views. Mempools are not shared between nodes, so the
   effect depends on where the close was submitted:
   - **to one node:** it behaves like one crashed validator. The others keep committing, with a
     timeout in every round of five views;
   - **to two or more nodes:** a commit needs four consecutive good leaders (`docs/devnet.md`),
     which no longer exist, so **finality stops** until the transactions expire. Submitting it
     again repeats the stall.
6. The epoch then cannot close at all: a close is all or nothing and the epoch does not shrink.
   Prepaid escrows with a receipt stay locked, because a client can cancel only an open one
   (`execution.rs:649`), workers are not paid, and new receipts stop when the submit window ends.
   The way out today is a build with a longer view time on every validator.

**With `consensus_epoch_length` L above 1**, step 2 holds only for the last view of each pacemaker
epoch (`view % L == 0`):

- In every other view there is no timeout vote and no certificate. Each replica moves to the next
  view when its own timer expires (`pacemaker/implementation.rs:145-149`).
- Deadlines are cumulative: view `k` of the epoch ends at epoch start + `k` × 2 s
  (`pacemaker/implementation.rs:520-600`). Time saved by fast views is available to a later one, so
  the threshold is not always 2 s. It is between 2 s, in the first view, and at most `L` × 2 s, in
  the last view after fast ones (20 s for `L` = 10).
- So a close of more than 2 s can commit if it falls into a view with enough time left, and fail in
  another. Only a close that needs more than `L` × 2 s always exceeds the view. Steps 3 to 6 then
  apply unchanged: the late proposal belongs to an old view and is dropped in both cases.
- The price is that a failed view can also wait that long, which is why the default is 1
  (`src/node/config.rs`, `epoch_length`).

With `L` = 1, a single-validator network recovers because no one else can form the timeout certificate: the node
extends its view and then processes its own proposal. That result does not carry over.

If the leader builds in time but validators need longer than the rest of the view, votes and
timeout votes race. The code does not guarantee either outcome.

### 3. Finalized records are never deleted

Execution deletes only zero allowances (`BlockExecution::delete`, `execution.rs:269`; its one
caller is in `finish`). Witness pruning removes signatures from blocks, not state. So these stay
forever:

- `job:<id>` (about 4 KB, mostly the worker's hybrid public key in hex), `escrow:<id>`,
  `task:<id>`;
- `jobs:epoch:<n>` and `escrows:epoch:<n>`, one JSON array each. Every block that adds an id
  rewrites and hashes the whole array, so the cost per block grows through the epoch.

`escrows:epoch:<n>` is also **not complete** in one case. If one block holds an escrow, then the
close, then another escrow, the last one replaces the block's pending index of epoch `n` with that
of `n + 1` (`EpochIndex::push`, `execution.rs:57`). The ids added for epoch `n` earlier in that
block are never written to `escrows:epoch:<n>`. The close itself still sees them, so refunds are
correct, and all validators agree on the result. But a later walk over the stored index misses
those `escrow:` records.

## Options

### A. Settle in batches over several blocks (recommended)

A close moves the epoch to `closing`. Each following block settles at most `N` records, in index
order, from a cursor in the state. The block that settles the last record computes the rewards and
opens the next epoch.

- For: keeps the epoch and window rules; work per block is bounded for any epoch size.
- Against: a new epoch state and an empty-block rule (blocks must advance the cursor even without
  transactions). Rules are needed for receipts, escrows, slashes and unbonding that arrive while
  the epoch is closing.

### B. Settle each job when its own challenge window ends

- For: spreads the work and pays workers sooner; the close only distributes rewards.
- Against: with the global windows of SOW §8.1 all jobs become due at the same moment, so it still
  needs the batches of option A. It also changes when workers are paid.

### C. Cap the receipts and escrows per epoch

- For: the smallest change, and a hard safety bound.
- Against: caps revenue per epoch far below the planned load, and a client can fill the cap with
  cheap escrows unless a minimum prepay or fee applies.

### D. Anchor batches of receipts by Merkle root

This is what vault ADR-0003 describes ("one Merkle-anchored batch"); per-receipt records are a
divergence from it.

- For: state and close cost follow the number of batches, not receipts.
- Against: a new receipt format, data availability and proofs for challenges and refunds. The
  largest change.

### E. Only raise `max_view_time` or shorten the epoch

No consensus code changes, but every crashed leader costs a longer pause, the limit remains, and
the 60-minute epoch is an accepted decision (vault ADR-0003).

## Deleting finalized records

With any of A to C:

1. Replace each JSON array with one key per entry (`jobs:epoch:<n>:<seq>`) and a counter. Adding
   an id then costs the same at any epoch size. Write entries for every epoch a block touches:
   today's index drops ids in an escrow, close, escrow block (see Problem 3), and deletion that
   walks the index would leave those records behind forever. For records written before the
   change, scan the `escrow:` keys instead of trusting the index.
2. Delete `job:`, `escrow:` and index entries when their record is settled, or a fixed number of
   epochs later. Deletions already enter the state commitment as empty values.
3. Replay protection must survive. A receipt names its epoch, so an old receipt cannot apply
   again. A `job_id` can be reused for a new escrow unless a small `task:<id>` status stays.
4. `GET /v1/tasks/{id}` can then answer for old tasks only from that status or from an indexer.

## Recommendation

A, with the per-entry index and deletion in the same state-format change, so that validators
upgrade once. Until then, keep testnet epochs small enough to close: measure the close on the
slowest validator and stay well below 2 s, also with a longer `consensus_epoch_length`, because the
close may fall into the first view of a pacemaker epoch. Submit the close to **one** node only.

## Effect on existing chains

All of A to D change execution results and stored state. They need a coordinated upgrade of every
validator, and in practice a new genesis, because history would replay differently.

## Decisions needed from the owner

1. Option A, B, C or D, and whether C is wanted earlier as a safety bound.
2. `N`, the records settled per block. It should follow from a measurement on the slowest
   supported validator, and be a genesis parameter.
3. What is accepted while an epoch is closing: new escrows and receipts for the next epoch, or
   none.
4. How long finalized jobs and escrows are kept, and whether `task:<id>` stays forever.
5. Whether per-receipt settlement remains the target, given vault ADR-0003's Merkle batches.

## Owner decisions (2026-12-22)

Recorded before implementation, per the repository agent instructions.

1. **Option A** — settle in batches over several blocks. The close is stretched over about 30
   blocks at the planned load.
2. **`N` = 10,000 records per block** (genesis parameter). Basis: 21,399 records ≈ 0.62 s of
   execution in the release harness after 74dd91b; at the planned 74 receipts/s an hour has
   ~266,000 records, so N = 10,000 closes an hour in ~27 blocks. Must be re-measured on the
   slowest supported validator before mainnet.
3. **While an epoch is closing, new escrows and receipts for the next epoch are accepted.**
   Rules for escrows, slashes and unbonding during closing are part of the implementation.
4. **Finalized `job:`, `escrow:` and index records are deleted after settlement.** A small
   `task:<id>` status stays forever for replay protection and `GET /v1/tasks/{id}`.
5. **Per-receipt settlement remains the target** (no Merkle-batch rewrite in this change).
   Divergences to record in a vault ADR: vault ADR-0003 and REWARDS.md §4 describe
   Merkle-anchored batches and a `worker_pubkey` field in the receipt payload; this change
   keeps per-receipt records and removes the worker public key from the stored job record
   (verification uses the registered worker key).

Related changes authorized in the same round:

- Remove the worker public key from the stored job record.
- Delete records after settlement (see decision 4).
- MIR amounts use 6 decimal places (fractional rewards; integer division today zeroes small
  shares).
- Epoch reward budget default 6,845 MIR instead of 6,944 (600M MIR over 10 years).
- The 40% capacity pool is not distributed while capacity is self-reported: it stays
  undistributed and rolls over, matching vault ADR-0004's MVP zero-denominator rollover and
  the owner decision of 2026-11-12. Distribution resumes when the benchmark and test tasks
  of vault ADR-0025 exist.
