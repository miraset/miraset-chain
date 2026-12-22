# Chain growth on one validator (2026-12-22)

Task cost after settlement was measured at `4d63f1a` in a short run; everything else at `e2c35ff`,
where settled records were not deleted yet. The forecast is calculated from both.

## Method

Seven independent single-validator chains, 3 phases of 45 minutes, one block per second
(`--min-block-interval-ms 1000`), signatures kept 1 hour or forever. After each phase the node was
stopped and `db compact` gave the exact size; `db verify` passed on all seven. Scripts:
`scripts/devnet/growth/`.

| Case | Load | Compacted size after 135 min |
|---|---|---|
| idle, 1 h retention / archive | none | 41.7 / 51.7 MB |
| transfers, 1 h / archive | 10/s | 494 / 680 MB |
| tasks, 1 h / archive | 5 escrows/s, receipts while accepted | 520 / 742 MB |
| mixed, 1 h | 20 items/s | 1 213 MB |

**The short run** (2026-12-22): one chain keeping all signatures, 5 escrows and receipts per second for
about 8 minutes, two epochs of 5 minutes, both closed and settled, then compacted: 66.9 MB for 599
blocks, 2,300 paid tasks and 98 refunded escrows. `db verify` passed. A two-hour run with several
cases was started and stopped early, so this figure has not been checked against a second load.

## Cost per item (on disk, compacted)

| Item | Permanent | Signatures, dropped after the retention window |
|---|---|---|
| Empty block | 2.1 KB (long run) | about 4.4 KB |
| Transfer | 4.1 KB | 4.0 KB |
| Task, settled (escrow transaction, receipt, status) | **13.4 KB**; 21.7 KB at `e2c35ff` | 13.4 KB |

Measured is a settled task with its signatures, 26.8 KB. The split is calculated: the signature part
is the one measured at `e2c35ff`, and nothing about signatures has changed since.

At `e2c35ff` the model predicted the mixed chain, which was not used for the fit, at 1 219 MB against 1 213 MB
measured (+0.5 %). The long-run empty-block cost comes from replaying the same inserts and pruning
in redb for 156 retention windows (3 years at 7 days); on the measured run that replay is within
1 %.

## Forecast (7-day signature retention, 1 block/s, compacted)

| Period | Idle | 1 task/s | 5 tasks/s | 74 tasks/s | 280 tasks/s |
|---|---|---|---|---|---|
| 1 month | 10 GB | 53 GB | 227 GB | 3.2 TB | 12 TB |
| 2 months | 16 GB | 94 GB | 409 GB | 5.8 TB | 22 TB |
| 6 months | 37 GB | 257 GB | 1.1 TB | 16 TB | 62 TB |
| 1 year | 70 GB | 501 GB | 2.2 TB | 32 TB | 121 TB |
| 2 years | 134 GB | 988 GB | 4.4 TB | 63 TB | 239 TB |
| 3 years | 199 GB | 1.5 TB | 6.6 TB | 95 TB | 358 TB |

All figures are calculated (`scripts/devnet/growth/model.py`). 74 and 280 tasks/s were never run for
long; no load above 5 tasks/s was used for the byte costs. An epoch of 74 tasks/s settles in 27 blocks
behind the next one (`adr/proposal-bounded-epoch-finalization.md`).

## Limits

- The live file is larger than the compacted one, up to 1.6 times here: provision twice the table.
- One validator only. Certificates carry one signature of about 3.4 KB per voter, so more
  validators add to the 7-day window (roughly 10 GB for 5; estimate, not measured).
- The signature share of a task comes from about 11 900 receipts per chain at `e2c35ff`, the settled
  total from 2,300 tasks.
- The jobs and escrows of the epochs still unsettled come on top; they are deleted with the epoch.
- Without `--min-block-interval-ms`, load produces more blocks, each with the empty-block cost.
- Growth of accounts, workers and archived epochs is not modelled.

## What reduces it

Settled `job:` and `escrow:` records are deleted and jobs no longer repeat the worker's public key.
Together that is the step from 21.7 to 13.4 KB per task. Most of it is the key: settling
the last 959 tasks of the short run freed only about 0.3 KB each. What stays is the block body (escrow
transaction and receipt), the task status and one reward entry per paid worker and epoch. Going
further means dropping old block bodies, which needs state sync.
