# Proposal: bounded epoch finalization and deletion of finalized records

**Status:** Option A accepted by the project owner and implemented on 2026-12-22. [As built](#as-built)
describes the code; everything before it is the analysis that led there and describes the code
before the change.
**Date:** 2026-12-22
**Still to do:** a protocol ADR in the vault, because this touches vault ADR-0003 (60-minute epoch,
batched settlement) and SOW §8.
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

1. **Option A** — settle in batches over several blocks, about 30 of them at the planned load.
   The next epoch opens at once and the old one settles in the background.
2. **`N` = 10,000 records per block** (genesis parameter). Basis: 21,399 records ≈ 0.62 s of
   execution in the release harness after 74dd91b; at the planned 74 receipts/s an hour has
   ~266,000 tasks, so N = 10,000 settles an hour in 27 blocks. Must be re-measured on the
   slowest supported validator before mainnet.
3. **While an epoch is closing, new escrows and receipts for the next epoch are accepted.**
   Rules for escrows, slashes and unbonding during closing are part of the implementation.
4. **Finalized `job:`, `escrow:` and index records are deleted after settlement.** A small
   `task:<id>` status stays forever for replay protection and `GET /v1/tasks/{id}`.
5. **Per-receipt settlement remains the target** (no Merkle-batch rewrite in this change).
   Divergences to record in a vault ADR: vault ADR-0003 and REWARDS.md §4 describe
   Merkle-anchored batches and a `worker_pubkey` field in the receipt payload; this change
   keeps per-receipt records and removes the worker public key from the stored job record. The
   receipt anchor cannot be recomputed from that record, so a `HashMismatch` challenge can no
   longer be upheld; validators check the anchor and both signatures before they anchor a receipt.

Related changes authorized in the same round:

- Remove the worker public key from the stored job record.
- Delete records after settlement (see decision 4).
- MIR amounts use 6 decimal places (fractional rewards; integer division today zeroes small
  shares).
- Epoch reward budget default 6,845 MIR instead of 6,944 (600M MIR over 10 years).
- Total emission is at most 600,000,000 MIR.
- The 40% capacity pool is not distributed while capacity is self-reported: it stays
  undistributed and rolls over, matching vault ADR-0004's MVP zero-denominator rollover and
  the owner decision of 2026-11-12. Distribution resumes when the benchmark and test tasks
  of vault ADR-0025 exist.

## As built

Code: `src/app/chain_app/settlement.rs` (the walk), `src/core/worker_epochs.rs` (what a worker's
record keeps per epoch). Tests: `src/app/chain_app/settlement_tests/`.

### One rule for two unfinished epochs

The close transaction moves epoch `n` to `Closing` and opens `n + 1` in the same block. **Whatever a
block carries belongs to the current epoch, `n + 1`.** Epoch `n` settles after the payload of each
block, also of empty ones, and nothing in a block can change its outcome:

| Question | Rule |
|---|---|
| When may `n` close? | After `epoch_seconds`, after the last challenge window in it, and only when `n - 1` has settled. So at most two epochs are unfinished. |
| Receipts | Name the current epoch and need an escrow locked in it, for work that started in it. A receipt for an escrow of `n` is refused whether or not the walk has reached the escrow. |
| Challenges | Only against jobs of the current epoch; the windows of `n` are over. |
| Escrow cancellation | Unchanged: an open escrow of `n` can be cancelled until the walk refunds it. Both return the same amount. |
| Unbonding | Bond is released when the epoch it was unbonded in has settled. Bond unbonded in `n + 1` stays slashable for the work of `n + 1`. A slash burns the active stake first, then the oldest unbonding part. |
| Penalties | Count for the epoch in which they are applied. A worker's record keeps the two latest penalized epochs, so a slash in `n + 1` does not lift one in `n`. |
| Who shares the rewards of `n` | Workers that were bonded when `n` closed. Leaving or being slashed in `n + 1` does not take them away. |
| Budget of `n + 1` | Opens with one fresh budget. What `n` leaves unpaid is added when `n` has settled, before `n + 1` can close. |

Before this, the next epoch opened only at the end of the settlement. The RPC then refused all
receipts meanwhile, work started meanwhile could never be paid, and bond unbonded meanwhile was
released before the work it backed could be challenged.

### The walk

Each block settles at most `close_records_per_block` records (genesis, default 10,000, at most
20,000), in this order:

1. every task of the epoch: pay the job, refund a challenged one, or refund an unused escrow. Its
   job, escrow and index entry are deleted and `task:<id>` stays;
2. every worker with a paid task: its share of the compute pool;
3. every worker that began to unbond in the epoch: the bond.

So an epoch settles in ⌈(tasks + paid workers + unbonding workers) / limit⌉ blocks: 27 for the
266,400 tasks of an hour at 74 tasks/s. No step reads all registered workers. An idle chain makes a
block per second, so this takes about half a minute; the next epoch is open the whole time.

A record that is missing, unreadable or inconsistent is left alone and counted in
`unsettled_records`. No normal path leads there. Refusing the block instead would stop the chain,
because each later block would meet the same record.

### Rewards and emission

- The compute pool (60%) is paid by eligible tokens. Shares are differences of a running total, so
  they add up to exactly the pool.
- Rewards are stored one per worker (`rewards:epoch:<n>:<seq>`) and stay. `GET /v1/epochs/{id}`
  assembles `worker_rewards` from them. It lists workers with a paid task, not every registered one.
- `emission:minted` counts everything ever minted. A reward is paid only as far as 600,000,000 MIR
  allow, and a budget, carry-over included, is at most what is left.

### Versions

Storage schema 5, canonical encoding 4 and network id domain `MIRASET:NETWORK:v2`. Data directories
of older versions, including the intermediate commits 966753e, a992997 and 01587ba, are refused by
name before any other check. There is no migration: a chain on these rules needs a new genesis.

### Open with the owner

- **The paused capacity pool.** Its 40% rolls into the next budget, 60% of which is compute rewards.
  With a constant budget of 1000 the payouts are 600, 840, 936, 974 … 1000: after a few epochs the
  compute workers receive the whole budget. To send it elsewhere, change `undistributed` in
  `finalize_epoch`. — **Owner decision 2026-12-22: keep the rollover, no separate reserve**
  (vault ADR-0025, accepted; the pool stays undistributed and rolling over until the capacity
  verification of ADR-0025 works end to end).
- **`price_per_token`** defaults to 1 MIR per output token (`default_price_per_token`).
- **Escrows locked late.** With the default windows receipts are accepted for the first 40 of 60
  minutes. An escrow locked after that cannot be used: its epoch takes no more receipts and the next
  one needs its own escrow. It is refunded, and work in progress when an epoch closes is not paid.
  This was so before the change too.
- Not approved and not changed: slashing of coordinators, allowances, escrow cancellation, the
  minimum bond, the block interval and the emission split.
