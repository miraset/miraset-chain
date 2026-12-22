# Chain growth on one validator (2026-12-22)

Measured at `e2c35ff`. Later commits up to `9932143` do not change stored bytes.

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

## Cost per item (on disk, compacted)

| Item | Permanent | Signatures, dropped after the retention window |
|---|---|---|
| Empty block | 2.1 KB (long run) | about 4.4 KB |
| Transfer | 4.1 KB | 4.0 KB |
| Task (escrow transaction, receipt, job record) | **21.7 KB** | 13.4 KB |

The model predicts the mixed chain, which was not used for the fit, at 1 219 MB against 1 213 MB
measured (+0.5 %). The long-run empty-block cost comes from replaying the same inserts and pruning
in redb for 156 retention windows (3 years at 7 days); on the measured run that replay is within
1 %.

## Forecast (7-day signature retention, 1 block/s, compacted)

| Period | Idle | 1 task/s | 5 tasks/s | 74 tasks/s | 280 tasks/s |
|---|---|---|---|---|---|
| 1 month | 10 GB | 75 GB | 335 GB | 4.8 TB | 18 TB |
| 2 months | 16 GB | 138 GB | 626 GB | 9.0 TB | 34 TB |
| 6 months | 37 GB | 387 GB | 1.8 TB | 26 TB | 98 TB |
| 1 year | 70 GB | 761 GB | 3.5 TB | 51 TB | 194 TB |
| 2 years | 134 GB | 1.5 TB | 7.0 TB | 102 TB | 385 TB |
| 3 years | 199 GB | 2.3 TB | 10.5 TB | 153 TB | 576 TB |

74 and 280 tasks/s are arithmetic only: closing an epoch exceeds the 2 s view time well below that
load (`adr/proposal-bounded-epoch-finalization.md`).

## Limits

- The live file is larger than the compacted one, up to 1.6 times here: provision twice the table.
- One validator only. Certificates carry one signature of about 3.4 KB per voter, so more
  validators add to the 7-day window (roughly 10 GB for 5; estimate, not measured).
- Receipts were accepted only in the first 40 minutes, because the test never closed the epoch.
  Per-receipt cost therefore comes from about 11 900 receipts per chain.
- Without `--min-block-interval-ms`, load produces more blocks, each with the empty-block cost.
- Growth of accounts, workers and archived epochs is not modelled.

## What reduces it

`job:` and `escrow:` records are never deleted. They are about 5 KB of the 12 KB of data a task
leaves for good, and take 8 KB pages for a 4.7 KB record. Deleting them after finalization needs the
decision in the ADR above. Dropping old block bodies needs state sync.
