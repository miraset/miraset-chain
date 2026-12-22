# Devnet performance baseline and measurement procedure (TODO 8.5.3)

**Status:** measured devnet baseline. **No throughput, latency or stability target is approved**
(PRD: no target until workload, hardware and procedure are approved through the requirements
gate). The numbers below describe one laptop running five containers; they are not production
evidence, and the drafts in `docs/HotStuff-rs.md` §7 (≥1000 TPS, p50 < 1.5 s WAN) remain drafts.

Decisions (2026-11-10, project owner): measure on the local Docker devnet with `tc netem` WAN
emulation; workload is a transfer + compute-receipt mix; record a baseline only; provide a soak
script and leave the 72-hour run to the owner. The short validation soak was skipped by the
owner (2026-11-10); `soak.sh` has not been run end to end yet.

## Workload

`miraset-chain loadgen` (`src/loadgen/`) offers an **open-loop** load at a fixed rate:

| Property | Value |
|---|---|
| Item mix | transfers and coordinator-signed compute receipts; `--receipt-share` (default 0.15, close to the block caps of 100 transfers and 20 receipts) |
| Senders | `--senders` throwaway Ed25519 accounts (default 32), funded from the faucet before the run; each sends transfers to the next one |
| Receipts | `--receipt-streams-per-node` streams per node (default 1); each receipt debits a sender as client (cost 1), credits a per-stream worker (reward 1), 100 tokens |
| Placement | each sender and each receipt stream is pinned to one node. Nodes do not gossip mempools, so an item is proposed only when its node leads a view |
| Rate | `--rate` items/s across all nodes, split evenly over generators; each generator keeps one request in flight |
| Fee | 10 on every transfer (no fee competition) |

**Latency** is measured from the item's **scheduled** send time (so a slow node's queueing is
counted, not hidden) to the arrival of the first `commit_block` event on the observer node
(`/v1/events/blocks` of the first `--rpc`) after which committed state shows the item: the sender's
account nonce has passed the transfer's nonce, or `/v1/tasks/{id}` reports the receipt settled.
Commit events are published after the block's state is written. Stamping error is bounded by the
observer read round (`max_observer_round_ms`, `mean_observer_round_ms`). Items never observed
committed are reported as `uncommitted` and are **excluded from the percentiles**; read the two
together.

**Window:** the first `--warmup-secs` are excluded. `offered`/`admitted`/`rejected`/latency count
items *scheduled* in the window; `committed_per_sec` counts commits *observed* in the window
(throughput, including warm-up items).

Robustness: a dropped commit stream is re-established (`observer_reconnects`); a send that fails
in transport is re-sent only after committed state shows it did not already commit; a receipt
the chain refuses does not hide later settled ones. Memory is bounded for long soaks (counters
plus 4 bytes per in-window latency sample), and progress is logged every 60 s.

## Environment and procedure

```bash
docker compose down -v && docker compose up -d --build   # fresh 5-validator chain
scripts/devnet/bench.sh --profile lan --rates "25 50 100 200 400" --duration 90 --warmup 15
scripts/devnet/bench.sh --profile wan --rates "25 50 100 200 400" --duration 90 --warmup 15
scripts/devnet/soak.sh --duration 72h --rate 20            # not yet run (see below)
```

Each run writes `bench-results/<run>/` (git-ignored): `environment.txt` (git revision and whether
the tree had uncommitted changes, image ID, CPU, memory, kernel, Docker, netem state), one JSON
report per rate, loadgen logs, and `summary.md`. After every rate `check_consensus.py` requires
all five validators to agree at every height (with shaping cleared during the check only: a
per-height check through netem takes hours).

WAN profiles (`scripts/devnet/netem.sh`, applied to each validator's egress through a sidecar
that shares its network namespace): `wan` 25 ms ± 5 ms normal, 0.1% loss per egress (~50 ms
validator RTT); `wan-far` 75 ms ± 15 ms, 0.5% loss (~150 ms RTT). The load generator is not
shaped: its requests arrive undelayed, responses and commit events are delayed once. All five
validators share one host's CPUs, so CPU contention is part of every result.

## Results (2026-11-10)

Host: Intel Core i7-10870H (8 cores / 16 threads), 30 GiB RAM, Linux 7.0.0-42-generic,
Docker 29.7.2; image `sha256:cd034ec08255…` for both sweeps (code of 0a8f654). Load: 32
senders, receipt share 0.15, 90 s per rate with the first 15 s excluded. Latencies in ms.
Every admitted item committed (`uncommitted` 0, `rejected` 0), and all five validators agreed
at every height after every rate.

**LAN (no shaping)**

| offered/s | committed/s | tx p50 ms | tx p95 ms | tx p99 ms | rcpt p50 ms | rcpt p95 ms | rejected | uncommitted | block interval ms | txs/block | gen lag ms | observer round ms | reconnects |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 25 | 25.06 | 175.2 | 361.8 | 429.2 | 174.4 | 282 | 0 | 0 | 29.8 | 0.6 | 4.4 | 10.6 | 0 |
| 50 | 50.14 | 201.4 | 498.6 | 607.4 | 194.9 | 498.8 | 0 | 0 | 33.8 | 1.4 | 9.3 | 15.2 | 0 |
| 100 | 99.91 | 211.4 | 647.1 | 835.6 | 206.4 | 671.5 | 0 | 0 | 36.9 | 3.1 | 2.7 | 3.5 | 0 |
| 200 | 198.08 | 240.7 | 863.3 | 1080.9 | 241 | 873.3 | 0 | 0 | 43.7 | 7.3 | 3.8 | 10.4 | 0 |
| 400 | 396.79 | 300.2 | 1640.8 | 2304.9 | 300 | 1619.5 | 0 | 0 | 57.4 | 19.4 | 3.3 | 10.2 | 0 |

**WAN (`wan` profile, ~50 ms validator RTT, 0.1% loss)**; the 400/s rate was not measured (the
run was interrupted)

| offered/s | committed/s | tx p50 ms | tx p95 ms | tx p99 ms | rcpt p50 ms | rcpt p95 ms | rejected | uncommitted | block interval ms | txs/block | gen lag ms | observer round ms | reconnects |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| 25 | 24.62 | 677.8 | 1330.7 | 5847.6 | 671.8 | 1330 | 0 | 0 | 109 | 2.3 | 8.4 | 276.4 | 0 |
| 50 | 50.18 | 706.9 | 1568.2 | 4273.2 | 704.1 | 1514.6 | 0 | 0 | 118.2 | 5 | 2.7 | 288.5 | 0 |
| 100 | 101.68 | 1381.4 | 14173.8 | 18250.4 | 1427.5 | 13003.5 | 0 | 0 | 193.7 | 18.6 | 2.5 | 615.7 | 0 |
| 200 | 199.27 | 2504.4 | 13833.2 | 18192.3 | 3203.2 | 10833.7 | 0 | 0 | 193.9 | 34.1 | 92.8 | 1165 | 0 |

Reading:

- LAN did not saturate up to 400/s: committed throughput follows the offered rate and blocks
  stay far below the 100-transfer cap (mean 19.4, max 100 at 400/s). Median latency rises
  slowly (175 → 300 ms) but the tail grows with load (p99 0.43 → 2.3 s, max 4.2 s at 400/s),
  consistent with items waiting for their own node's leader turn (finding 1).
- WAN at 25–50/s: median ≈ 0.7 s; p95 ≈ 1.3–1.6 s; p99 4–6 s.
- WAN at 100–200/s: throughput still follows the offered rate, but the **longest gap between
  blocks reached about 10 s** (max block interval 10.0–10.1 s, against 0.36 s at 25/s), and
  p95 rose to 13–14 s (max ≈ 22 s). Not explained yet (finding 10).
- The observer's read round grows to 0.6–1.2 s under WAN at 100–200/s, so commit stamping
  error there is up to about one second; small relative to the tail.

## Findings

Observed while building and running the measurement; none is fixed here.

1. **No mempool gossip.** An item waits until the node that admitted it leads a view, so
   latency depends on leader rotation (with five validators, up to four other leaders before
   it). The LAN tail growth is consistent with this. Candidate for 8.4.3 (submission to
   several nodes was not measured).
2. **The mempool is unbounded and does linear work per insert** (duplicate scan and full sort by
   fee, sender, nonce). Under sustained overload it grows without limit and admission slows
   down. 8.4.3 admission limits.
   **Fixed after these measurements** (e421ace, TODO 8.4.3): bounded, indexed mempool.
3. **Admission does not verify signatures, nonces or balances**; only duplicates (400) and
   draining (503) are refused. Invalid items occupy the mempool until block production skips
   them. 8.4.3.
   **Fixed after these measurements** (e421ace): admission checks committed state, and items
   that fail execution are evicted. The baseline numbers predate both changes; rerun the sweep
   before comparing.
4. **Blocks are produced continuously, also when empty**: about 30–35 blocks/s on the idle
   five-validator devnet (LAN), about 500/s on a single validator. Every block is stored, so
   chain data grows with wall time, not only with load (the soak will quantify it). Candidate:
   produce empty blocks only at a minimum interval.
5. **Per-block caps** (100 transfers, 20 receipts) bound throughput at one full block per view;
   at the measured rates blocks averaged at most 34 transfers (WAN 200/s) and only individual
   blocks reached the cap (LAN 400/s), so the caps were not the limit in these results.
6. **Ordering at equal fee is by sender, then nonce.** With equal fees a low-sorting sender
   always goes first; under sustained overload higher-sorting senders can starve. 8.4.3.
7. **The mempool is not durable**: items admitted but not yet committed are lost when the node
   restarts (seen in the observer-restart e2e test; clients must resubmit).
8. Commit events (`/v1/events/blocks`) are published after the block's state is written, so a
   client that sees `commit_block` can read the committed state immediately (relied on by the
   latency measurement; verified in `lib/hotstuff_rs`).
9. Finding (b) from the scenario work (quadratic block production) was fixed in 9974e82 before
   these measurements; a full 100-transfer block no longer makes a leader miss its view
   (`tests/block_production.rs`).
10. **Multi-second commit stalls under WAN at ≥100/s.** With the `wan` profile, gaps of about
    10 s without any committed block appeared at 100 and 200 items/s (not at 25–50/s, and never
    on LAN up to 400/s). The cause was not investigated here; candidates are view timeouts with
    backoff after a lost or late proposal, and block sync stalls. Needs a reproduction with
    consensus logs before any WAN finality target is discussed (8.5.2 review, 8.4.1 transport).
    **Mechanism reproduced (2026-11-12, 8.5.2 F2; WAN confirmation pending in 8.5.3):** the pacemaker gives each view in an epoch an
    absolute deadline (epoch start plus k × `max_view_time`), so a view that fails after fast
    views waits out their saved slack, up to `epoch_length × max_view_time` = 10 s with the old
    defaults (10 × 1 s), consistent with the measured 10.0–10.1 s maximum. `tests/view_timing.rs`
    reproduces it in process (one of five validators crashed: longest gap 5.0 s with
    `epoch_length` 10, 2.05 s with 1). Owner decision: `epoch_length` default is now 1, fixed per chain in genesis
    (`protocol.consensus_epoch_length`). The WAN
    rows above were measured with 10 and must be re-measured (8.5.3).

## What remains open for 8.5.3

- Target approval: the owner has to approve (or reject) throughput/finality targets against
  this baseline through the requirements gate.
- The soak: `scripts/devnet/soak.sh` has not been run end to end. Validate it with a short run
  (e.g. `--duration 30m`), then run `--duration 72h` on a machine that can be dedicated for three
  days. Expect chain data to grow with wall time (finding 4).
- Real multi-host WAN measurements (this baseline is emulated on one host).
- Reconfiguration scenarios: blocked while validator-set changes are disabled (8.3.3).

## Idle baseline (2026-11-13, TODO 8.5.3 step 3)

Current code after 8.5.2 / 8.4.1 (genesis `consensus_epoch_length` 1, Noise transport, byte
budgets), git `af63ae1`. Isolated Docker devnet, 5 validators, `--profile observe`, no load,
30 min; values from Prometheus over the last 25 min (`docs/measurement-plan.md` §4.5). Same host
as the 2026-11-10 baseline. Per validator; the five agree within the ranges shown.

| Measure | Value |
|---|---|
| Committed blocks | 23.1 /s, all empty (payload 53 B) |
| Commit interval (consensus) | p50 29 ms, p99 0.32 s |
| View timeouts | ≈ 0.0013 /s (one per ~12 min) |
| Chain DB growth | 120–133 MB/h → **2.9–3.2 GB/day, ≈ 1.1 TB/year per validator at zero load** |
| Disk per empty block | ≈ 1.4–1.6 KB (block, certificate with signatures, indexes, redb overhead) |
| Signing guard | 300 KB, constant |
| Resident memory | 68 MB after 30 min, rising ~105 MB/h in step with the database (see finding 12) |
| CPU | 0.11 cores |
| P2P traffic | 52.7 KB/s each way (≈ 4.5 GB/day) |
| Open fds / threads | 22 / 30, flat |
| P2P rejections, unreadable blocks | 0 |
| Disk write bytes (`/proc/self/io`) | not available inside the container |

Findings:

11. **Idle chain growth is dominated by empty blocks.** With epoch length 1 every view that
    commits produces a block whether or not there is work, about 23 per second. That is roughly
    3 GB per validator per day with no transactions at all. Any disk-growth estimate under load
    starts from this floor. Options (empty-block suppression, pruning, longer `max_view_time`
    when idle) are owner decisions (plan §9 decision 4).
    **Decided 2026-11-13:** empty-block heartbeat, at most one empty block per second when idle
    (`src/app/chain_app/heartbeat.rs`, TODO 8.5.3 step 3); this baseline predates it and is
    to be re-measured.
12. **Memory follows the redb page cache, not a leak.** RSS rises smoothly while the file grows
    in allocation steps (node0: 10 MB → 68 MB as the DB went 0.6 MB → 72 MB). `RedbKVStore`
    opens with redb's default 1 GiB cache, so RSS should level off near 1 GiB plus the process
    base. To confirm in the long soak; a configurable cache size would bound it.
13. `miraset_process_write_bytes_total` is missing in the containers (`/proc/self/io` not
    readable there); disk writes must come from `docker stats` or the host until fixed.

## Empty-block heartbeat: idle and 10 000/s (2026-11-13)

Git `0844356` (heartbeat 1 s, `max_view_time` 2 s). Isolated Docker devnet, 5 validators,
`--profile observe`; two 5-minute runs (owner request), metrics over the last 4 minutes, per
validator. For the load run only, the RPC submission limit was raised on the nodes
(`--rpc-submit-rate 100000 --rpc-submit-burst 100000`, scratch compose override) because one
loadgen container is one client and the default 50/s per client would have been measured
instead of the chain. Agreement checked at every recent height after each run (OK).

| Measure | Idle (0 tx) | Offered 10 000/s (256 senders, 15 % receipts) |
|---|---|---|
| Committed | — | **2 216 items/s** (1 847 tx/s + 369 receipts/s); 100 tx + 20 receipts in every block |
| Blocks | 1.0 /s, all empty (was 23/s) | 17 /s, none empty |
| Admission | — | 646 k admitted, 2.25 M refused with 429 (mempool per-sender quota: backpressure) |
| Latency of admitted items | — | tx p50 0.30 s, p90 1.5 s, p95 9.2 s, p99 187 s (queue); receipts p50 2.5 s, p99 9.5 s |
| Commit interval | p50 0.80 s, p99 2.0 s | p50 0.05 s, p99 0.25 s |
| Chain DB growth | ≈ 5 MB/h (1 block/s × ~1.5 KB) → ≈ 130 MB/day, ≈ 47 GB/year | 5.8–6.3 GB/h → **≈ 145 GB/day** (≈ 750 B per committed item) |
| Payload per block | 53 B | 48 KB |
| Memory (RSS) | 11 MB, +5 MB/h | 490–505 MB after 5 min, +4.4 GB/h (redb cache, see finding 12) |
| CPU | 0.026 cores | 0.66–0.96 cores |
| P2P traffic | 5.6 KB/s each way | 680–700 KB/s each way |
| Open fds | 22 | 106–337 (client connections) |
| View timeouts, P2P rejections, unreadable blocks | 0 | 0 |

Findings:

14. **The heartbeat cuts idle cost ~20×:** blocks 23/s → 1/s, disk ≈ 3 GB/day → ≈ 130 MB/day,
    CPU 0.11 → 0.026 cores, P2P 53 → 5.6 KB/s.
15. **Capacity is ≈ 2 200 committed items/s on this host, bounded by the block size cap**
    (`MAX_BLOCK_TXS` 100 + 20 receipts per block, every block full at ≈ 17 blocks/s). 10 000/s
    is not reachable without larger blocks or faster views; the mempool sheds the excess with 429
    and the tail latency of admitted items grows with the queue (p99 ≈ 3 min).
16. **Disk under full load ≈ 145 GB/day per validator** (≈ 750 B per committed item); at a
    hypothetical 10 000 committed items/s that would be ≈ 650 GB/day. Retention/pruning is an
    owner decision before any sustained high-throughput run.

## Strict 1 block/s: idle and 10 000/s, with RAM and network (2026-11-13)

`--min-block-interval-ms 1000` (owner request: at most one block per second, empty or not), on
top of the heartbeat and `max_view_time` 2 s. Same setup as above: 5 validators, two 5-minute
runs, metrics over the last 4 minutes; RPC submission limit raised for the load run.
Network: `eth0` byte counters inside each validator container over 240 s (all traffic: P2P and
client RPC) and `miraset_p2p_bytes_total` (P2P only). RAM: container memory (`docker stats`) and
process RSS. Agreement checked after the runs (OK).

| Measure (per validator) | Idle (0 tx) | Offered 10 000/s |
|---|---|---|
| Blocks | 1.0 /s, all empty | 1.0 /s, all full (100 tx + 20 receipts, 49 KB payload) |
| Committed | — | **120 items/s** (100 tx/s + 20 receipts/s) |
| Admission | — | 35 k admitted, 2.4 M refused with 429 (per-sender quota) |
| Latency of admitted items | — | tx p50 11.9 s, p99 13.6 s; receipts p50 65 s (queue) |
| Disk growth | ≈ 5 MB/h → ≈ 130 MB/day | 0.27–0.44 GB/h by file size (redb steps) ≈ 7–10 GB/day; ≈ 750 B × 120/s ≈ 7.8 GB/day |
| RAM (container) | 8–12 MB | 48–53 MB after 5 min |
| RAM (process RSS) | 10.7 MB, +5 MB/h | 51–56 MB, +0.3 GB/h (redb cache, levels off near 1 GiB) |
| CPU | 0.025 cores | 0.39–0.41 cores |
| Network, all (in / out) | 8.5 / 9.0 KB/s (0.07 Mbit/s each way, ≈ 1.5 GB/day total) | 1.33–1.43 MB/s in / 0.77–0.91 MB/s out (≈ 11 / 7 Mbit/s; mostly client submissions, 99 % refused) |
| Network, P2P only (each way) | 5.6 KB/s | 44.8 KB/s (0.36 Mbit/s) |
| View timeouts, P2P rejections | 0 | 0 |

Cluster of 5: idle RAM ≈ 50 MB, network ≈ 85 KB/s total; under the 10 000/s offer RAM
≈ 245 MB, network ≈ 10.7 MB/s total (≈ 86 Mbit/s), of which P2P ≈ 0.45 MB/s.

> **Superseded block limit (2026-11-13, later the same day):** the runs above used the old cap
> of 100 transactions + 20 receipts per block. Blocks are now bounded by 8 MiB of payload
> instead (`TODO.md` 8.5.3, "Block size 8 MiB"); throughput, disk and network under load must
> be re-measured. A single-validator release run built a 17 491-transfer (5.46 MB) block in
> ≈ 0.6–0.7 s.

17. **Strict 1 block/s caps throughput at 120 items/s** (block size cap per second), about 18×
    below the heartbeat-only capacity (≈ 2 200/s); disk under full load drops from ≈ 145 GB/day
    to ≈ 8 GB/day and P2P from ≈ 690 KB/s to 45 KB/s per validator. Client-facing bandwidth at
    an over-capacity offer is dominated by refused submissions, not by consensus.

## 8 MiB blocks at 1 block/s: idle and 10 000/s (2026-11-13)

Same setup as the strict 1 block/s runs (5 validators, `--min-block-interval-ms 1000`, two
5-minute runs, metrics over the last 4 minutes, RPC submission limit raised for the load run),
after blocks became bounded by 8 MiB of payload instead of 100 transactions + 20 receipts
(`d61f7e9`). Agreement OK up to height 329 after the runs.

| Measure (per validator) | Idle (0 tx) | Offered 10 000/s (+ 15 % receipts) |
|---|---|---|
| Blocks | 1.0 /s, all empty (53 B) | 0.92 /s, mean interval 1.08 s, max 2.57 s; mean 7 507 tx + 256 receipts, max 9 968 tx; mean payload 2.95 MB |
| Committed | — | **7 174 items/s** (6 938 tx/s + 237 receipts/s) |
| Admission | — | 2.01 M tx admitted, 0.45 M refused 429 (per-sender quota); receipts 68 k admitted, 0.37 M refused 429 |
| Latency of admitted items | — | tx p50 7.2 s, p99 9.9 s; receipts p50 4.8 s, p99 6.1 s |
| Commit interval | p50 0.80 s, p99 1.97 s | p50 1.18–1.25 s, p99 4.7–4.8 s |
| Disk growth | ≈ 5.5 MB/h → ≈ 130 MB/day | 2.03 GB in ≈ 5.5 min (≈ 6.5 MB/s) → **≈ 0.5 TB/day**; payload alone 2.7 MB/s ≈ 234 GB/day (storage ≈ 2.3× payload) |
| RAM (container) | 8–14 MB | 1.14–1.16 GiB after 5 min |
| RAM (process RSS) | 10.7 MB | 1.2–1.24 GB, still growing at the end (redb cache plus ≈ 50 k pending items); not shown to level off in 5 min |
| CPU | 0.03 cores | 0.99–1.03 cores |
| Network, all (in / out) | 8.7 / 9.2 KB/s | 3.5–3.6 MB/s in / 3.0–3.2 MB/s out (≈ 29 / 25 Mbit/s) |
| Network, P2P only (each way) | 5.6 KB/s | 2.15–2.22 MB/s (≈ 17.5 Mbit/s) |
| View timeouts, timeout certificates, P2P rejections | 0 | 0 |

Cluster of 5: idle RAM ≈ 55 MB, network ≈ 90 KB/s; under load RAM ≈ 5.7 GiB, network
≈ 33 MB/s (≈ 260 Mbit/s), of which P2P ≈ 11 MB/s.

18. **8 MiB blocks raise throughput at 1 block/s from 120 to ≈ 7 200 items/s (60×)**; blocks
    averaged 2.95 MB, about a third of the limit. The limit now is admission, not block size:
    without mempool gossip a block carries only its leader's pool, and the per-sender quota
    refused 18 % of offered transactions and 84 % of receipts. Costs scale with it: ≈ 1 CPU
    core, ≈ 1.2 GB RSS and ≈ 0.5 TB/day of disk per validator, ≈ 17.5 Mbit/s P2P each way.
    Commit intervals stretch (p99 ≈ 4.8 s, 0.92 blocks/s) without view timeouts; the
    signature-cost risk from the review stays open at full 8 MiB blocks, which this load did
    not reach. RSS growth must be checked in a longer run.

## Stress test: stepped load to saturation (2026-11-13)

`scripts/devnet/stress.sh` (raw outputs kept outside the repository). 5 validators, 8 MiB blocks,
`--min-block-interval-ms 1000`, `max_view_time` 2 s, RPC submission limit raised, each node
limited to 2.5 GiB of memory. Transfers only (receipts are capped per coordinator and would hide
the transaction ceiling). Four loadgens × 256 senders × 7 500 tx/s were to start 150 s apart
(7.5k → 15k → 22.5k → 30k tx/s); metrics over the last 90 s of each step. Host: 16 cores,
30 GB RAM, shared by the 5 validators, Prometheus and the loadgens.

**What actually ran:** loadgens 3 and 4 never sent load. Their faucet funding transfers were
refused with 503 (mempools full), so the offered load was 7.5k tx/s, then 15k tx/s for the rest
of the run. The ceiling is already visible at 15k.

| Measure (per validator) | 7.5k tx/s offered | 15k tx/s offered (3 windows, same picture) |
|---|---|---|
| Committed | **7 405 tx/s** (all admitted) | **5 900–7 130 tx/s** (saturated) |
| Blocks | 1.0 /s, 2.76 MB | **0.51–0.57 /s**, 4.3–4.8 MB (up to 19 678 tx, the mempool cap) |
| View timeouts | 0 | **0.24–0.29 /s** (one view in four), timeout certificates 0.28–0.37 /s |
| Commit interval | p50 1.0 s, p99 3.9–4.7 s | p50 1.6–2.1 s, p99 4.9–9.5 s |
| Admission | — | 503 "mempool full" for 55 % of offered transactions (3.6 M), 429 per-sender quota 0.03 M |
| Latency of committed tx (whole run) | — | p50 8.4–12.6 s, p99 18–19 s, max 35 s |
| CPU (process) | 0.86–0.88 cores | 1.15–1.30 cores (peaks ≈ 2 cores) |
| RAM (process RSS) | 0.61–0.66 GB | 1.3–1.7 GB (peak container 1.6 GiB of the 2.5 GiB limit) |
| Disk (`chain.redb`) | ≈ 0.95 GB after 2.5 min | 3.8 GB after ≈ 10 min (≈ 6.3 MB/s, ≈ 0.55 TB/day) |
| Network, all (in / out) | 2.9–3.0 / 2.6–2.8 MB/s | 3.9–4.2 / 3.2–3.7 MB/s (≈ 33 / 30 Mbit/s) |
| Network, P2P (each way) | ≈ 2.2 MB/s | 1.9–2.7 MB/s |
| Faults | none | no OOM kill, no restart, no ERROR log line, no P2P rejection; agreement OK up to height 432 |

Host: used memory peaked at 22 GB (9.4 GB still available); the cluster moved ≈ 37 MB/s
(≈ 300 Mbit/s) at saturation.

19. **Measured ceiling on this host: ≈ 7 000 tx/s** (5 validators, 1 block/s, 8 MiB blocks),
    below the earlier 10–12k estimate. Past it, offering more does not commit more: blocks grow
    toward the 20 000-transaction mempool cap (4–5 MB), a full block no longer fits a 2 s view
    (the leader waits up to 1 s for the block interval, then builds the block; replicas then
    re-execute it; signature checks are serial on both), so one view in four times out and
    the block rate halves. Committed throughput stays near 7 000 tx/s, but latency and its
    tail double.
20. **Overload is shed safely:** mempools fill and refuse with 503, nothing crashes or forks,
    memory stays bounded (≤ 1.7 GB RSS), and the chain keeps committing through the view
    timeouts. The cost is latency (p99 ≈ 19 s) and refused submissions.
21. **Where the ceiling comes from, by measured effect:**
    - per-transaction CPU on one thread: signature check plus execution, once by the leader and
      once by every replica;
    - the strict 1 s block interval spends part of the 2 s view before production starts.

    Candidate fixes, none measured yet:
    - verify signatures in parallel (or once, at admission, with a cache);
    - start the strict interval when the parent is received, not from its timestamp;
    - cap a block's transactions so a block always fits the view;
    - raise `max_view_time`;
    - drop the strict block interval: blocks then come as fast as the CPU allows (see the
      heartbeat-only run).
22. **Test-harness gap:** the stress script funds each loadgen's senders when it starts, which
    fails once mempools are full; offered load above 15k tx/s was not reached. Pre-funding
    (a loadgen "fund only" mode) is needed to go further.

## Stress test 2: parallel signature checks (2026-11-13)

Same setup as stress test 1 (`scripts/devnet/stress.sh`, 5 validators, 8 MiB blocks, 1 block/s,
2 s views, 2.5 GiB per node, transfers only), with two changes:

- **Node:** transaction signatures are verified across up to 8 threads before execution: by
  validators for the whole payload, and by the leader for pending transactions, each verified
  once while it waits in the pool (`src/app/chain_app/signatures.rs`). New block timing metrics:
  leader wait before building, build time, and validation time.
- **Harness:** every loadgen funds its senders before any load (`--start-delay-secs`, funding
  in batches with 429/503 retry), so all four steps ran this time: 7.5k, 15k, 22.5k and 30k
  tx/s offered.

| Measure (per validator) | 7.5k offered | 15k offered | 22.5k offered | 30k offered (host saturated) |
|---|---|---|---|---|
| Committed | 7 120–7 230 tx/s | **9 260–9 850 tx/s** | 8 520–9 060 tx/s | 6 015 tx/s |
| Blocks | 0.91 /s, 2.9 MB | 0.75–0.77 /s, 4.6–4.7 MB | 0.64–0.65 /s, 5.0–5.2 MB | 0.36 /s, 6.2 MB |
| Leader wait (1 block/s limit), mean | 0.51–0.56 s | 0.15–0.33 s | 0.05–0.22 s | 0–0.29 s |
| Leader build, mean (p99) | 0.15–0.16 s (0.25–0.47) | 0.29–0.35 s (0.50–0.74) | 0.36–0.44 s (0.74–0.98) | 0.60–0.81 s (1.0–1.5) |
| Validate, mean (p99) | 0.28 s (0.50) | 0.60–0.64 s (1.45–1.47) | 0.88–0.91 s (1.49) | 1.50–1.55 s (2.7–2.9) |
| View timeouts | 0 | **0** | 0.08–0.09 /s | 0.35 /s |
| Commit interval p50 / p99 | 1.4–1.5 / 4.8 s | 1.3–1.4 / 4.7–4.8 s | 1.4–1.5 / 4.9 s | 3.0–3.3 / 9.7–27 s |
| CPU (process) | 1.07–1.10 cores | 1.9–2.0 | 2.1–2.2 | 2.2 (peaks 4) |
| RAM (RSS) | 0.63–0.67 GB | 1.42–1.45 GB | 1.47–1.53 GB | 1.50–1.61 GB |
| Network all, in / out | 3.0–3.1 / 2.7–2.9 MB/s | 4.7–4.9 / 4.0–4.3 MB/s | 5.4–5.6 / 4.2–4.6 MB/s | 5.9–6.0 / 4.4–4.8 MB/s |

Whole run:

- **Admission:** 503 for 6.2 M of 10.9 M offered transactions (mempools full), 429 for 0.06 M.
- **Latency:** loadgen p50 7.4–15.7 s, p99 21–40 s.
- **Faults:**
  - no OOM kill, restart or fork; agreement OK up to height 528;
  - node0 logged 156 `accept error: Too many open files` on its RPC listener at the top steps
    (it serves funding, observation and a fifth of the load for four loadgens).
- **Host:** node CPU summed to 14.4 of 16 cores at 30k, and the loadgens fell behind their
  schedule by up to 25 s, so the 30k step measures the shared host, not the node.

Micro-benchmark (release, this host, 20 000 pending transfers, `bench_refresh_on_a_full_pool`):
the leader's pre-pass takes 115 ms the first time (verifies all) and 8 ms per later block (all
cached); a validator's parallel pass over 20 000 signatures takes 103 ms, against ≈ 0.8 s
serially. Histogram buckets for `miraset_block_txs` and `miraset_block_payload_bytes` were
widened for 8 MiB blocks (dashboards keyed on the old `le` values change).

23. **Parallel signature checks raise the measured ceiling from ≈ 7 000 to ≈ 9 800 tx/s
    (+40 %)** at 15k offered. View timeouts there disappear (0 instead of one view in four),
    and leader build drops to 0.15–0.35 s.
24. **Validation is now the longest step** (0.6 → 1.5 s mean as load and host contention
    grow). *Corrected by stress test 3 (finding 27): it is still signature checks under CPU
    contention, not execution.* Original text: not signatures: what remains is serial execution (account reads and JSON
    (de)serialisation, state commitment) plus CPU contention on a host running five
    validators and four loadgens. On a dedicated host per validator the curve above 15k is
    expected to hold better, but that is unmeasured. Next optimisation target: execution and
    state encoding.
25. **Point 2 (start the strict interval when the parent arrives), not implemented, by
    measurement.**
    - The leader's wait is 0.5 s at 7.5k: that is the 1 block/s limit doing its job.
    - At saturation it falls to 0.05–0.3 s: a small part of the view next to validation
      (0.9–1.5 s).
    - Counting the interval from the parent's arrival instead of its timestamp would make
      every wait longer, not shorter.
26. **RPC file-descriptor limit:** under four loadgens, node0's HTTP listener ran out of file
    descriptors (156 accept errors; the node kept running and committing). Raise `nofile` for
    validator containers and bound concurrent RPC connections (follow-up).

## Stress test 3: where validation time goes (2026-11-14)

The owner asked to speed up block validation with a binary state encoding instead of JSON and
fewer state reads, then repeat the stress test. A profile came first.

**Isolated profile** (release, this host otherwise idle, one validator on redb, a 20 000-transfer
block, phase timers):

| Phase | Time |
|---|---|
| signatures (8 threads) | 176 ms |
| payload hash | 30 ms |
| canonical re-encoding check | 10 ms |
| decode | 4 ms |
| **execute (account reads, JSON)** | **5.4 ms** |
| **finish (JSON writes, state commitment)** | **0.1 ms** |

Account reads and JSON are ≈ 2.5 % of validation. A binary state encoding would change the
state commitment, so every validator would have to upgrade together, for ≈ 5 ms per block.
**Not done.** The earlier claim that validation was dominated by "account reads and JSON" (finding 24)
was wrong.

**Changes instead:**
- validators hash the payload bytes they received (after the canonical check) and the leader
  hashes the bytes it encoded, instead of encoding the payload once more (block format and
  hash unchanged);
- per-phase validation metrics (`miraset_block_validate_{decode,signatures,execute,finish}_seconds`).

**Stress test 3** (`scripts/devnet/stress.sh`, same setup as test 2):

| Measure (per validator) | 7.5k offered | 15k | 22.5k | 30k (host saturated) |
|---|---|---|---|---|
| Committed | 7 170–7 380 tx/s | **9 160–9 570 tx/s** | 8 810–9 150 | 6 425–6 970 |
| Blocks | 0.91–0.93 /s, 2.95 MB | 0.72–0.75 /s, 4.7 MB | 0.65–0.67 /s, 5.1 MB | 0.37–0.40 /s, 6.4 MB |
| Validate, mean | 0.26 s | 0.57 s | 0.86 s | 1.47 s |
| — signatures | **0.22 s** | **0.51 s** | **0.77 s** | **1.31 s** |
| — decode + hash | 0.03 s | 0.05 s | 0.07 s | 0.12 s |
| — execute | 0.004 s | 0.008 s | 0.013 s | 0.029 s |
| — finish | < 0.001 s | < 0.001 s | < 0.001 s | 0.003 s |
| Leader wait / build | 0.63 / 0.14 s | 0.16–0.31 / 0.25–0.29 s | 0.02–0.26 / 0.34–0.44 s | 0–0.15 / 0.67–0.78 s |
| View timeouts | 0 | 0.05–0.07 /s | 0.09–0.11 /s | 0.35–0.37 /s |
| CPU / RSS | 1.06 cores / 0.62 GB | 1.8 / 1.4–1.6 GB | 2.1 / 1.4–1.8 GB | 2.2 / 1.5–1.8 GB |

Agreement OK up to height 528; no OOM, restart or fork; node0 again logged ≈ 160 RPC
`Too many open files` accept errors (finding 26). Node CPU summed to 13.3 of 16 cores, and the
loadgens fell up to 40 s behind schedule at 30k.

27. **Validation is 85–90 % signature checks at every load level**; execution and state
    writing stay ≤ 2 % (≤ 30 ms even at 6.4 MB blocks). Throughput matches stress test 2
    within run-to-run noise (≈ 9 200–9 600 tx/s at 15k offered).
28. **On this host the signature phase is CPU contention, not node code.**
    - Isolated, 8 threads verify 20 000 signatures in 103–176 ms (5–9 µs each).
    - On the devnet the same phase costs 29 µs per signature at 7.5k offered and 80 µs at
      30k: four validators verify the same block at the same moment, each with 8 threads,
      on 16 shared cores, next to four loadgens signing and sending 30k tx/s.
    - The per-validator ceiling on dedicated hardware cannot be measured on one host. It needs
      one machine per validator, with load generated elsewhere.
29. **Remaining levers, in order of expected effect:**
    - dedicated validator hosts (measurement, no code);
    - verify each transaction once per node: admission already verifies it, so a shared
      per-node cache would let the leader's pre-pass and its own validation skip it (saves
      about 2 of 7 verifications per transaction cluster-wide; the replicas' critical path is
      unchanged without mempool gossip);
    - batch ed25519 verification (≈ 2× faster) is not recommended for consensus: batch and
      single verification can disagree on adversarial signatures, which could split
      validators.

## Stress test 4: verified-signature cache and RPC descriptor fix (2026-11-14)

**Changes:**

- **Verified-signature cache** (`src/mempool/signature_cache.rs`): one per node, keyed by the
  SHA-256 of a transaction's canonical bytes, signature included. RPC admission records a
  transaction once it is pooled. The leader's pre-pass and every validation pass skip cached
  transactions and record the ones they verify.
  - Block validity is unchanged: only verified transactions are recorded, and the key covers
    everything the signature check reads.
  - Bounded at 100 000 entries (≈ 8 MB), oldest first.
  - Release micro-benchmark, 20 000 transactions: leader pre-pass 113 → 8 ms and validator
    pass 113 → 5 ms when cached.
- **RPC descriptors:**
  - the node raises its soft open-file limit to the hard limit at start (1 024 → 524 288 in
    the devnet image);
  - the RPC listener holds at most `clamp((soft − 256) / 2, 32, 4096)` connections, and new
    clients wait in the kernel backlog at the bound;
  - validators get `ulimits: nofile 65536` in compose.

Same setup as stress tests 2–3:

| Measure (per validator) | 7.5k offered | 15k | 22.5k | 30k (host saturated) |
|---|---|---|---|---|
| Committed | 7 450–7 650 tx/s | **11 390–11 810 tx/s** | 9 500–10 500 | 8 580–9 430 |
| Blocks | 0.97–1.0 /s, 2.9 MB | 0.95–0.99 /s, 4.5 MB | 0.75–0.77 /s, 4.7–5.1 MB | 0.57–0.63 /s, 5.5–5.6 MB |
| Leader wait / build | 0.67–0.69 / 0.06 s | 0.25–0.31 / 0.12–0.13 s | 0.02–0.22 / 0.16–0.17 s | 0–0.09 / 0.24–0.31 s |
| Validate (signatures) | 0.19 s (0.15) | 0.45 s (0.38) | 0.62 s (0.53) | 0.94 s (0.81) |
| View timeouts | 0 | **0** | 0–0.03 /s | 0.16–0.17 /s |
| Commit interval p50 / p99 | 1.3–1.4 / 4.8 s | 1.0–1.1 / 4.7 s | 1.2–1.4 / 4.7–4.9 s | 1.5–1.7 / 4.9 s |
| CPU / RSS | 0.87 cores / 0.67–0.70 GB | 1.7 / 1.34–1.38 GB | 1.9 / 1.45–1.61 GB | 2.2 / 1.44–1.78 GB |
| RPC open descriptors (max) | 334 | 642 | 946 | **1 274** |

Whole run:

- **Latency:** loadgen p50 6.5–8.7 s, p99 14.7–16.6 s; stress test 3 had p99 21–40 s.
- **RPC:** no `accept error` on any node (≈ 160 on node0 before). The 1 274 descriptors at 30k
  would have exceeded the old 1 024 limit.
- **Faults:** no OOM kill, restart or fork; agreement OK up to height 616.
- **Host:** node CPU summed to 12.1 cores.

30. **The verified-signature cache raises the ceiling to ≈ 11 600 tx/s (+24 % over stress test 3)**
    at 15k offered, with the block rate back near 1 /s and no view timeouts. Above that, the
    shared host's CPU still decides (30k: +35 % over test 3, 0.17 view timeouts/s).
31. **The RPC descriptor limit is fixed:** zero accept errors with peaks of 1 274 open
    descriptors per node.
32. **Review after this run** (rust-reviewer). These fixes landed after stress test 4 and are
    covered by unit and integration tests, not by this run; no throughput effect is expected:
    - *HIGH:* idle connections could hold every RPC slot, including the one `/livez` needs.
      A connection with no traffic for 60 s is now closed (SSE keep-alives count), and one
      client address may hold at most a quarter of the slots.
    - Admission records a transaction in the cache only once it is pooled, so refused
      submissions cannot churn it.
    - Validation records the verified transactions of a block that failed on another one.
    - RPC connections set `TCP_NODELAY`.


## WAN under load: livelock and adaptive block budget (2026-11-15)

`scripts/devnet/wan_load.sh` (raw outputs kept outside the repository). Same devnet as stress
tests 2–4 (5 validators, 8 MiB blocks, `--min-block-interval-ms 1000` unless noted, `max_view_time`
2 s, transfers only, 256 senders). A netem profile on every validator's egress, then fixed
offered rates, 150 s each, with metrics over the last 90 s. `wan` is 25 ms ± 5 ms and 0.1 % loss
per egress (≈ 50 ms RTT). `wan-nojitter` is the same without jitter, and `wan-noloss` is 25 ms
with no loss. This is the WAN re-measurement left open by 8.5.2 (F2 epoch length 1, F5 blacklist
liveness).

| Run | Offered | Committed (loadgen) | Blocks /s | View timeouts /s | Payload / block |
|---|---|---|---|---|---|
| `wan`, before | 1 000 | 138 tx/s (backlog 65 536) | 0.03–0.07 | 0.36–0.39 | 0.53 MB |
| `wan`, before | 2 500+ | funding never committed (300 s) | — | — | — |
| `wan-nojitter`, before | 1 000 | ≈ 700 tx/s (backlog 16 779) | 0.12–0.21 | 0.28–0.33 | 0.49–0.56 MB |
| `wan-nojitter`, before | 5 000 | **0** | **0** | 0.37–0.39 | — |
| `wan-nojitter`, sync trigger 20 s | 1 000 / 5 000 | 885 / **0** | 0.44–0.53 / 0 | 0.29–0.31 / 0.43–0.47 | 0.51 MB / — |
| `wan-noloss`, before | idle / 5 000 | — / **5 027 tx/s** | 1.0 / 0.97–0.99 | **0** / **0** | — / 1.89 MB |
| `wan-nojitter`, adaptive budget | 1 000 | 917 tx/s (no backlog) | 0.41–0.48 | 0.23–0.27 | 0.67–0.76 MB |
| `wan-nojitter`, adaptive budget | 5 000 | **1 035 tx/s** | 0.31–0.35 (one node lagging) | 0.31–0.33 | 0.8–1.1 MB |
| same, no strict block interval | 1 000 / 5 000 | 770 / **1 892 tx/s** | 0.31–0.61 / 0.43–0.48 | 0.29–0.39 / 0.24–0.31 | 0.44 / 1.6–1.7 MB |
| adaptive, sync response timeout 10 s | 5 000 | 752 tx/s (one node at 0 blocks/s) | 0–0.31 | 0.29–0.35 | 0.74–1.2 MB |

Every run: no fork, agreement OK at every height, no restart or OOM, `p2p_dropped` 0.

33. **WAN livelock (fixed):** with 50 ms RTT and 0.1 % loss the chain stopped committing at
    5 000 tx/s. Without loss, the same rate committed in full with no view timeout, so the cause
    is loss-limited TCP, not latency. CUBIC on one stream per validator pair carries about 1 MB/s
    at this loss (Mathis estimate, not measured per stream). A block of up to 8 MiB cannot reach a
    quorum within a 2 s view. The view times out, the mempool grows, and the next leader proposes
    a full block again. **Fix (owner decision 2026-11-15): adaptive block budget**
    (`src/app/chain_app/block_budget.rs`, `docs/devnet.md`). With it the same load commits about
    1 000 tx/s (1 900 without the strict 1 s block interval) instead of 0.
34. **Sync trigger amplified it (fixed):** sync started after 3 s without progress, so after a
    single 2 s view timeout. The server answered with up to 12 MiB of blocks the client mostly
    had (24–43 sessions per node, 0–19 blocks synced). The 1.5 s response timeout then ended the
    session and blacklisted the server, while the rest of the response still occupied the
    connection that proposals and votes use. The trigger now waits at least 3 view times (6 s);
    with 20 s, sessions dropped to 0–5 per node and 1 000 tx/s committed 885 tx/s instead of ≈ 700.
35. **netem jitter reorders packets:** per-packet jitter reorders bursts, and TCP treats that
    as loss. Node1 counted 3.9 % retransmitted segments at 0.1 % configured loss, most of them
    spurious (DSACK). `wan` therefore overstates the damage; the `*-nojitter` profiles were added,
    and real paths reorder much less.
36. **Open: about one view in three still times out under 0.1 % loss**, even with 0.45 MB
    blocks and with no strict block interval. Without loss there are none, and the transport
    drops nothing, so some messages arrive late. Next: a delivery-time histogram per message
    kind in the transport, and BBR plus `tcp_slow_start_after_idle=0` on a host that has BBR.
    This bounds WAN throughput with loss to about 1–2k tx/s on this setup.
    **Update 2026-11-18: fixed.** Mostly a validator that missed one block and could not catch
    up until a timed sync; vendored patch #22 syncs it at once (findings 42–43).
37. **Open: a lagging validator does not catch up under loss** (8.5.2 F5 note, now measured).
    In three loaded runs one node fell behind (0–0.013 blocks/s) with 16–128 blacklistings. A
    10 s sync response timeout did not help (16 blacklistings, node at 0 blocks/s). A sync
    response of up to 12 MiB over a ~1 MB/s stream, which also carries consensus traffic, is the
    likely cause. The chain kept committing with the other four nodes.
    **Update 2026-11-18: fixed**, mainly by `tcp_slow_start_after_idle=0`; the sync client
    fixes reduce the residual lag further (findings 39–41).
38. **The strict 1 s block interval halves WAN throughput under loss** (1 035 vs 1 892 tx/s at
    5 000 offered). It does not cause the timeouts (0.3 /s either way).

## Lagging validator under WAN load: slow start after idle (2026-11-18)

`scripts/devnet/wan_catchup.sh OUT wan-nojitter 1000` (raw outputs outside the repository):
the WAN devnet above with 1 000 tx/s offered to node0–3. node4 is frozen with `docker pause`
for 60 s (its connections and netem shaping kept), then resumed; every 5 s the script records
all heights for 240 s. It also samples `ss -tin` on every validator and keeps the node logs,
which now include one `EndSync` line per sync session (vendored patch #18) and the send-delay
histogram `miraset_p2p_send_delay_seconds{kind}` (time from queueing a message to writing its
frame). Three runs per variant. "Lag" is the highest height of node0–3 minus node4's, after
node4 first came within 3 blocks (it did within 5–15 s in every run).

| Variant | Max lag after catch-up | Time > 5 behind | Lag at end | Committed (loadgen) | Pending at end | Timed-out views |
|---|---|---|---|---|---|---|
| `59e04aa` | 37 / 63 / 16 | 51 / 81 / 35 % | 1 / 55 / 12 | 814 / 745 / 573 tx/s | 4 k / 21 k / 25 k | — |
| sync fixes | 12 / 41 / 23 | 23 / 71 / 59 % | 0 / 41 / 16 | 677 / 694 / 645 tx/s | 58 k / 16 k / 24 k | 38 / 37 / 40 % |
| `59e04aa`, slow start after idle off | 9 / 7 / 6 | 5 / 3 / 11 % | 0 / 3 / 0 | 890 / 981 / 925 tx/s | 0 / 0 / 9 k | 24 / 16 / 28 % |
| sync fixes, slow start after idle off | **3 / 5 / 4** | **0 / 0 / 0 %** | 2 / 1 / 4 | **1 009 / 1 005 / 910 tx/s** | **0 / 0 / 0** | 9 / 17 / 31 % |

Every run: agreement OK at every height, no fork.

39. **TCP slow start after idle was the main cause of late delivery under loss.** Linux resets a
    connection's congestion window to 10 segments after one idle retransmission timeout
    (`net.ipv4.tcp_slow_start_after_idle=1`, the default). Consensus traffic on the one stream
    per validator pair is bursty, so `ss -tin` showed `cwnd` back at 10 between proposals and
    every multi-MB proposal or sync response started at ≈ 290 KB/s (50 ms RTT). With the setting
    at 0 for each validator's network namespace, proposals written more than 0.25 s after
    queueing fell from 9–12 % to 1–3 % (more than 1 s: 1–3 % to 0–0.4 %), votes from ≈ 3 % to
    under 1 %. The setting is now in `docker-compose.yml` (`sysctls`, per container), and the
    node logs a warning at start when it is on (`src/network/host_tuning.rs`); hosts outside
    compose must set it themselves (`docs/devnet.md`).
40. **Block sync client bugs found on the way (fixed, vendored patches #18–#21):** a replica
    synced with itself (its own broadcast advertisement, about one session in five); a response
    holding only blocks the replica already had was dropped with the PC that would commit them,
    and the server blacklisted; a late answer to an earlier request was dropped; requests asked
    for 50 blocks (up to 12 MiB) that could not arrive within the 1.5 s response timeout. The
    client now adapts the request size (halving to 1 block, then growing the timeout up to 8×),
    starts a session after its highest certified block, applies known-block responses' PCs and
    forwards the validator-set updates they commit. Alone these changed little (rows 1–2: within
    run-to-run variance); with slow start after idle off they reduced the residual lag further
    (maximum 6–9 → 3–5 blocks, three runs each; rows 3–4).
41. **Still open after this run:** 9–31 % of views time out at 0.1 % loss with slow start after
    idle off (explained and fixed in findings 42–43); BBR is still unmeasured (no module on
    this host). The vendored `progress_and_validator_set_update_test` sometimes hangs on
    `59e04aa` too (2 of 4 runs), unrelated to these changes.

## View timeouts under WAN loss: missed certified blocks (2026-11-18)

`scripts/devnet/wan_load.sh OUT wan-nojitter "1000 5000"` on the devnet above, now with
`tcp_slow_start_after_idle=0` (finding 39). New: a per-view trace
(`src/observability/view_trace.rs`, `RUST_LOG=info,miraset_chain::view_trace=debug`, passed with
`EXTRA_COMPOSE`): view start, proposal sent and received with its payload size, votes received,
certificates collected and timeouts, with event timestamps that merge across nodes.

| Variant | Offered | Committed (loadgen) | Backlog at end | View timeouts /s | Blocks /s |
|---|---|---|---|---|---|
| 2026-11-15, adaptive budget | 1 000 / 5 000 | 917 / 1 035 tx/s | 0 / 14 k | 0.23–0.27 / 0.31–0.33 | 0.41–0.48 / 0.31–0.35 |
| slow start after idle off | 1 000 / 5 000 | 872 / 2 678 tx/s | 0 / 6 k | 0.29–0.32 / 0.27–0.28 | 0.45–0.55 / 0.40–0.51 |
| same, view trace on | 1 000 | 1 039 tx/s | 0 | 0.25–0.28 | 0.53–0.57 |
| + patch #22, run 1 | 1 000 / 5 000 | 1 003 / **4 448 tx/s** | 0 / 26 k | **0 / 0–0.02** | 0.99–1.00 / 0.96–0.99 |
| + patch #22, run 2 | 1 000 / 5 000 | 1 003 / **4 447 tx/s** | 0 / 0 | **0 / 0–0.01** | 0.99–1.00 / 0.96–1.00 |

Every run: agreement OK at every height. One run each except patch #22 (two).

42. **Most view timeouts under loss came from one validator that had missed a block** (finding
    36, now explained). In the traced run 18 of 183 views timed out. In 13 of them node3 led: the
    proposal reached all validators within 0.1 s, but only node3 voted, because it proposed on a
    stale branch. Node3 had missed one proposal in eight over its slower inbound link (a proposal
    arriving after the replica left its view is dropped). Without the parent block it could not
    insert later proposals, so it also could not vote, and every view it led timed out. The
    other 5 were node0's views with 1.8–3.6 MB blocks: with node3 unable to vote, quorum needed
    all four other votes, and they arrived 1.3–1.7 s into the 2 s view. Upstream's event trigger
    never started a sync: it compares an advertised PC's view with the highest view *entered*,
    and node3 kept entering views through timeout certificates. Its timer waits 6 s after any
    progress, so node3 synced a few blocks every 7–10 s and fell behind again.
43. **Fixed by vendored patch #22:** a correct advertised PC for a block the replica does not
    hold, at least two views above its highest PC, starts a sync at once (never twice for the same
    block, at least 1 s after the previous such session). View timeouts fell to 0–0.02/s, blocks
    reached the 1 s interval limit, and 5 000 tx/s offered committed 4 450 tx/s (2.6k before, 1.0k
    on 2026-11-15). Review fixes (spacing measured from the end of a session, no repeat for a
    block, timers reset only if a session ran) landed after these two runs and were not
    re-measured; nor was a no-loss (LAN) check for needless syncs. Across a validator-set change
    the patch falls back to upstream's triggers (a PC for an unknown block is checked against the
    committed set).

## Re-measure, restart under WAN load, faults under load (2026-11-20 to 2026-11-23)

Same devnet. Runs of 2026-11-20 lost their Prometheus data: another service on the host held port
9090, so the observe profile's Prometheus never started (now `MIRASET_PROMETHEUS_PORT`); their
loadgen numbers are valid.

| Run | Offered | Committed (loadgen) | Backlog | View timeouts /s | Note |
|---|---|---|---|---|---|
| `wan-nojitter`, patch #22 with review fixes, 3 runs | 1 000 / 5 000 | 1 002–1 004 / 4 063–4 226 tx/s | 0 / 0–14 k | 0 / 0.01–0.04 | timeouts from the third run only |
| `lan`, HEAD / before #22 (`a240c83`) | 10 000 | 7 987 / 7 940 tx/s | 0 / 0 | 0 | no sync session on any node (no needless gap syncs) |
| `wan-far-nojitter` | 1 000 / 5 000 | **237 tx/s** (backlog 39 k, p50 45 s) / funding failed | | | open, finding 46 |

44. **A validator restarted under WAN load drifted behind with patch #22** (`wan_catchup.sh`,
    new `FAULT=stop`: node4 stopped 20 s, then started from its volume, 2 000 tx/s). Its inbound
    could not keep up at first, the gap-sync trigger fired again ~1.4 s after each session, and
    the sync client runs on the consensus thread: node4 spent 52 % of its time in 77 sessions,
    received 15–20 % of proposals (0.5–1 s late, others 77 ms) and ended 42 blocks behind.
    Without #22 (`a240c83`) it caught up after 61 s, swung up to 24 blocks behind and ended level.
    **Fixed:** the gap-sync spacing backs off (doubles while the missed block stays missing, at
    least 4 × the last session, capped at the 6 s timer, reset after a quiet spell). Two runs:
    caught up after 7 and 9 s, then at most 1–2 blocks behind; 3 sync sessions (2 % of the time);
    the chain reached height 330 instead of 192–234 in the same time.
45. **Faults under load** (`fault_load.sh`, plan step 5: `fault_suite.sh` while the load
    generator runs; per-fault report by `fault_summary.py`). Every fault passed on `lan` at
    5 000 tx/s and on `wan-nojitter` at 2 000 tx/s: crash and restart, pause, network partition,
    SIGKILL, chain data wiped and resynced from genesis. The faulted node was within 3 blocks
    2–4 s after recovery (resync from genesis 0–4 s); the longest commit gap during a fault was
    4.4 s on `lan` and 14 s on `wan-nojitter` (data wipe); agreement at every height, no safety
    halt. `lan`: 4 947 of 5 000 tx/s committed, nothing uncommitted at the end; 16 029 admitted
    transfers were lost because a restarted node's mempool is in memory, and their senders had
    to resume from the committed nonce. The first run showed the load generator itself stuck on
    that (19 % of the load refused until the end): it now detects the node's nonce-gap refusal,
    resumes from the higher of the node's and the observer's committed nonce, and reports `lost`
    (an upper bound: a transfer already in a committing block counts). The `wan-nojitter` run's
    throughput is not usable: the host suspended for 29 minutes during it (the chain resumed
    afterwards without a fault). Faults were short (the checks pass within seconds); longer
    faults, leader-in-view kills, disk-full, clock skew and remote-signer restarts (plan §4.3)
    are not covered yet.
46. **Open: `wan-far-nojitter` (150 ms RTT, 0.5 % loss) commits 237 of 1 000 tx/s** with a
    39 k backlog and 45 s median latency; funding at 5 000 tx/s did not complete. Not diagnosed
    (the traced run failed: its override file had been deleted).

## BBR, compute receipts, and the throughput the protocol needs (2026-11-24)

**Needed throughput** (vault, read 2026-11-24; secondary for this chain, whose HotStuff direction is
Proposed ADR-0016 while Accepted ADR-0013 settles on Sui). On-chain items per SOW: one receipt
anchor per job, epoch settlement batches (60 min), payments and escrow. With
`finance/simulations/sui_load_simulator.py` and `protocol/draft/architecture/FINAL_ARCHITECTURE.md`
(26 681 workers at month 60, 1–10 tasks per worker per epoch) and the 100K-worker variant 12:

| Scenario | Receipts /s, mean | Peak at 3–5× |
|---|---|---|
| Month 60, 1 task/worker/epoch | ≈ 7 | 25–40 |
| Month 60, 10 tasks/worker/epoch | ≈ 74 | 220–370 |
| 100 000 workers, 10 tasks/worker/epoch | ≈ 280 | 850–1 400 |

So the need is tens to a few hundred items per second on average and about 1–1.4k at peak at
the largest planned scale, matching the vault research ("tens–hundreds of TPS, headroom to ~1k+").
Note: ADR-0013 line 69 says "~26M tasks/day" for 26K miners at 10 tasks/epoch; its own numbers
give 6.4M (26 681 × 10 × 24). The table uses 6.4M.

**BBR** (`scripts/devnet/bbr.yml`: `net.ipv4.tcp_congestion_control=bbr` per validator namespace,
needs the host module `tcp_bbr`), transfers, same devnet:

| Profile | Offered | CUBIC | BBR |
|---|---|---|---|
| `wan-far-nojitter` (150 ms RTT, 0.5 % loss) | 1 000 | 208–237 tx/s, backlog 39–54 k, 34 % of views time out | **995–1 004 tx/s**, no backlog, 0 timeouts, 1 block/s (two runs) |
| `wan-far-nojitter` | 5 000 | funding never completed | **3 340 tx/s**, 0 timeouts (backlog drained in the 60 s drain; p50 48 s) |
| `wan-nojitter` (50 ms RTT, 0.1 % loss) | 5 000 | 4 063–4 226 tx/s, p99 62–88 s | **4 989 tx/s**, p99 8.3 s, 0 timeouts |
| `wan-nojitter` | 1 000 | 1 002–1 004 tx/s | 1 002 tx/s |

**Compute receipts** (`RECEIPT_SHARE=1`, `lan`): 500 → 500/s and 1 000 → 1 000/s committed with
nothing refused or left over (p50 5.9 / 7.0 s, 0.15 / 0.25 CPU cores per validator); 2 000 →
1 280/s with a growing backlog, at 0.45 cores. 1 280 is the load generator's limit, not the
chain's: its observer confirms at most 256 receipts per stream per block, five streams.

46. **`wan-far` throughput was loss-limited TCP (fixed by BBR).** The trace showed timeouts spread
    evenly over all leaders and nodes, and 0.2–0.5 MB proposals arriving 1–3.6 s into a 2 s view:
    CUBIC at 150 ms RTT and 0.5 % loss carries about 1 448 / 0.15 × 1.22 / √0.005 ≈ 170 KB/s per
    stream. BBR does not back off on random loss. Validators on lossy long-distance links should
    run BBR with `tcp_slow_start_after_idle=0` (`docs/devnet.md`); compose does not enable it by
    default, because it needs the host module (behaviour without it not verified).
47. **Receipts: at least 1 280/s on one host, above the planned peak** (~1.4k only at 100K workers).
    Two load-generator bugs hid this first: receipt clients were funded like one of 256 transfer
    senders and ran dry within seconds (every receipt then refused, 400), and one client per
    stream hit the node's per-client pending bound of 256 (429). Fixed in `src/loadgen/mod.rs`
    (clients funded for their stream, at most 32 receipts/s per client). Receipts over WAN are not
    measured: the generator sends them one at a time per node, so it caps them at about
    5 / (2 × egress delay) per second.


## Soak, extra faults under load, and the campaign report (2026-11-26)

Same host and devnet as above (5 validators, `stress-override.yml`, 8 MiB blocks, 1 block/s),
image from 60b4747 plus the remote-signer fix (972dd8c). Raw runs in `../runs/` (outside the repo).

**30-minute soak (plan step 6; owner decision: 30 min here, long soaks by the owner).**
`soak.sh --duration 30m --rate 5000 --senders 256 --interval 15 --profile lan` (50 % of LAN
saturation; transfers + 15 % receipts), resources from Prometheus:

| | Result |
|---|---|
| Committed | **4 996 items/s** of 5 000 offered (4 249 tx/s + 748 receipts/s), nothing lost or left uncommitted; 3 416 receipts refused 429 (per-client bound) |
| Latency | tx p50 / p95 / p99 5.8 / 8.2 / 8.4 s; receipts p50 / p95 6.8 / 8.2 s |
| Blocks | 1 597 in 27 min, mean interval 1 014 ms, no empty blocks under load |
| Safety | agreement at every height, 0 safety halts, 0 restarts |
| RSS per validator | 0.4 → 1.2 GiB in the first ~10 min, then flat (1.19–1.28 GiB; a small step when the redb file grew from 3 to 4 GiB) |
| Open fds / threads | 74–75 (node0, which also serves the load generator's observer: up to 337) / 38 |
| CPU per validator | 0.68–0.73 cores → **0.15 CPU-ms per committed item** |
| Disk per validator | `miraset_storage_bytes` slope 8.5 GB/h → **≈ 470 B per committed item** (file size grows in redb steps: 1.5 → 3.1 → 4.1 GiB) |
| P2P per validator | 3.2 MB/s (in + out) → **≈ 650 B per committed item** |

**Extra faults under load (plan §4.3, step 5).** `SUITE=fault_extra.sh fault_load.sh` at
1 000 tx/s (≈ 0.4 GB of chain data per validator in 15 min; the `MAX_DATA_MB` disk cap was
not working in these runs — fixed after review, see the TODO entry), on
`lan` and on `wan-nojitter` with BBR. "Gap" is the longest time the highest validator did not
commit during the step (heights sampled every 2 s, so ±2 s); "caught" is the time until the
faulted validator is within 3 blocks.

| Fault (node) | `lan` gap / caught | `wan-nojitter` + BBR gap / caught | Observed |
|---|---|---|---|
| Disk full (node4, data on a 256 MiB tmpfs, filled) | 2.1 s / 1 s after moving back to its volume | 6.9 s / 7 s | `SAFETY HALT: chain store write failed … No space left on device (os error 28)` 12–13 s after the fill, then a restart by the orchestrator; the quorum kept committing |
| SIGKILL of the current leader (node1) | 4.2 s / 1 s | 6.9 s / 4 s | one view lost, no halt |
| Two sequential crashes (node3 restarted, node2 stopped before node3 caught up) | 8.5 s / 1 s | 6.9 s / 4 s | longest gap of the suite: 3 of 5 voting until node3 is back |
| Clock +30 s (node4, libfaketime) | 4.2 s / 1 s | 5.6 s / 0 s | peers refuse node4's proposals ("block timestamp too far", 16–40 log lines per minute), so its leader views time out; node4 follows the chain |
| Clock +90 s (node4) | 6.3 s / 4 s | 7.0 s / 5 s | peers refuse its transport attestation (`bad_attestation` 439–472); node4 is isolated until its clock is fixed |
| Remote signer restart (node4 signs through a signer container) | 0 s / – | not run | the signer restarts in ~0.2 s; node4 reconnects with no failed signature, no halt, no restart |

48. **Soak: no growth after warm-up in 30 min.** RSS levels off at ≈ 1.2 GiB per validator under
    5 000 items/s; fds and threads are flat; agreement held. 30 minutes cannot rule out a slow
    leak: the owner's 24 h / 72 h soaks decide (`soak.sh` now records RSS and fds correctly).
49. **`soak.sh` recorded 0 open fds.** The validator is non-dumpable (key custody D4), so
    `/proc/1/fd` is unreadable from `docker exec`. Fixed: RSS and fds come from the node's own
    `miraset_process_*` gauges; the summary fits growth over the last 80 % as the plan says.
50. **A validator with `--remote-signer` crash-looped with a panic that hid its startup error**
    (fixed, 972dd8c). The node opens its own signing guard as well (GuardedNetwork); a container
    without it must refuse to start, but dropping the remote-signer client (which owns a tokio
    runtime) on the async start path panicked ("Cannot drop a runtime in a context where blocking
    is not allowed"), 23 restarts in a row with no readable cause. The client now shuts its
    runtime down without blocking (`test_client_can_be_dropped_inside_an_async_runtime`). A
    signer moved out of a validator takes a **copy** of the validator's guard made while the
    validator is stopped (`scripts/devnet/faults/node4-signer.yml`); both then refuse re-signing.
51. **Disk full halts safely.** The write failure triggers the safety halt (G2), the node exits
    and is restarted; the other four keep committing. The exit code (3) is covered by the e2e
    tests; Docker reports the code of the restarted process, not the halted one.
52. **Clock skew within the plan's prediction.** +30 s costs the skewed validator its own leader
    views (other validators accept up to 10 s ahead); +90 s exceeds the 60 s attestation
    tolerance and isolates it. Neither affected agreement. NTP within a few seconds is required
    (`docs/devnet.md`).

### Report: what 8.5.3 measured (plan step 7)

**Throughput and latency on this host** (one machine for five validators, so CPU is shared;
not a per-validator ceiling): saturation ≈ 11.6k tx/s on `lan` (stress test 4); 5 000 items/s
sustained for 30 min; receipts ≥ 1 280/s (generator limit); with BBR, 1 000 tx/s at 150 ms RTT
and 0.5 % loss and 5 000 tx/s at 50 ms / 0.1 %. Without BBR, lossy WAN links cap throughput
(findings 33, 46). The protocol's need (≈ 7–280 items/s on average, peaks ≈ 1–1.4k/s) is met on
`lan` and on `wan` with BBR.

> **Superseded 2026-12-22** by [chain-growth.md](chain-growth.md): with hybrid signatures and
> prepaid escrow one task costs about 21.7 KB permanently, not 470 B.

**Disk model** (per validator; `B_empty` from the heartbeat idle run ≈ 130 MB/day, per-item cost
≈ 470 B from the soak's storage slope; earlier file-size estimates gave ≈ 750 B, so read the
table as ±50 %):

| Committed items/s | GB/day | TB/year |
|---|---|---|
| 0 (idle, 1 block/s) | 0.13 | 0.05 |
| 7 (month 60, 1 task/worker/epoch) | 0.4 | 0.15 |
| 74 (month 60, 10 tasks/worker/epoch) | 3.1 | 1.1 |
| 280 (100K workers) | 11.5 | 4.2 |
| 1 000 (planned peak, if sustained) | 41 | 15 |
| 5 000 (soak) | 203 | 74 |

At the planned average load a validator writes about 1–12 GB/day without pruning; anything near
the peak sustained needs retention or pruning (open since finding 16). Since 2026-12-05 nodes
drop block signatures after `--witness-retention-hours` (default 7 days) and keep bodies; these
figures predate hybrid signatures and that retention, and must be measured again (8.5.3).

**Resources per committed item** (soak, per validator): 0.15 CPU-ms, ≈ 470 B disk, ≈ 650 B P2P;
RSS ≈ 1.2 GiB at 5 000 items/s.

**Faults:** crash, hang, partition, SIGKILL, resync from genesis, leader kill, sequential
crashes, disk full, clock skew and signer restart all kept agreement at every height with
0 unexpected safety halts; the quorum's longest commit gap was 8.5 s, and faulted validators
caught up within 0–7 s after recovery, on `lan` and on `wan-nojitter`.

**Open (not measured here):** the receipt ceiling (needs a block-contents RPC or a concurrent observer: an API change,
owner decision); the 24 h / 72 h soaks (owner); per-validator ceilings on separate machines; a
signer that stays down (fail closed) under load is covered by e2e tests only.

## Compute receipts over WAN (2026-11-26)

Receipts only (`RECEIPT_SHARE=1`), `wan-nojitter` (50 ms RTT, 0.1 % loss) with BBR
(`EXTRA_COMPOSE=scripts/devnet/bbr.yml`), 8 receipt streams per node (`RECEIPT_STREAMS=8`, new
`--receipt-streams-per-node`), one run per rate, image at 4fe47ea plus the loadgen change. Raw
output in `../runs/receipts-wan-20261126`.

| Offered | Committed | Refused / lost | Latency p50 / p99 | Observer round mean / max | View timeouts | CPU per validator |
|---|---|---|---|---|---|---|
| 500/s | **500/s** (65 000 of 65 000) | 0 / 0 | 5.6 s / 8.9 s | 1.7 s / 2.1 s | 0 | 0.15 cores |
| 1 000/s | **1 000/s** (130 000 of 130 000) | 0 / 0 | 6.3 s / 13.4 s | 5.3 s / 7.3 s | 0 | 0.26 cores |

Blocks every 0.99 s (max gap 2.4 s), 500 and 1 000 receipts per block, nothing pending at the
end, agreement at every height (438), no sync-server blacklisting.

53. **Receipts commit in full over WAN at the planned peak (1 000/s).** Before, the generator
    sent one receipt per node at a time, which capped it at about 5 / (2 × egress delay) per
    second on a shaped link; with 8 streams per node that cap is about 8× higher. The latency
    column is an upper bound: the observer confirms each receipt with its own read of the
    observer node over the same shaped link, and a read round took 1.7–5.3 s on average, so
    confirmation lags commit by up to one round (the report carries the round length). The
    receipt ceiling over WAN is not measured here: it needs the block-contents RPC or concurrent
    observer that is already an open owner decision.

## Receipt ceiling (2026-11-28)

Receipts only, `lan`, 8 receipt streams per node, one run per rate; the observer now confirms
receipts from block contents (`GET /v1/blocks/{height}`), so it no longer caps the measurement
(mean read round 6–13 ms, was 1.7–5.3 s per-task over WAN). Image at 0fdad52 plus the block
contents RPC; raw output in `../runs/receipt-ceiling-20261128`.

| Offered | Committed | Refused | Receipts / block | Blocks in window | Latency p50 / p99 | CPU per validator | View timeouts |
|---|---|---|---|---|---|---|---|
| 2 000/s | **1 981/s** | 847 × 429 (per-client bound) | 2 027 | 127 | 6.0 s / 9.6 s | 0.44 cores | 0 |
| 4 000/s | **2 968/s** | 132 333 × 503 (mempool full) | 3 014 | 128 | 6.5 s / 9.0 s | 0.73 cores | 0 |
| 8 000/s | **2 842/s** | 669 770 × 503 | 3 587 | 103 | 6.5 s / 11.7 s | 1.03 cores | 0 |

Nothing admitted was lost or left over, and agreement held at every height.

54. **The receipt ceiling on one host is about 3 000/s, set by the per-node receipt pool, not
    by execution.** CPU stays at or below one core per validator and no view times out. The
    excess is refused at admission with 503 (pool full). A node proposes only receipts it
    admitted (no mempool gossip), and holds each until it leads, up to N − 1 views, plus the
    two or three views to commit. At 800 receipts/s per node that is 6 000–7 000 pending
    against the pool's 5 000 (`MempoolLimits::max_receipts`, not configurable). At 8 000/s,
    larger blocks also stretch the block interval (103 instead of 128 blocks in the window).
    The ceiling is about twice the planned peak (1–1.4k/s at 100K workers). Raising it means a
    larger receipt pool or receipt gossip, neither needed for the planned load.

## Transport lanes without BBR (2026-11-28)

`--p2p-lanes` (TODO 8.4.6, `docs/adr/proposal-transport-striping.md`): N authenticated TCP
connections per validator pair, messages striped as 256 KiB fragments. CUBIC unless noted
(no `bbr.yml`), one load generator per run. Raw output in `../runs/lanes-*-20261128`.

| Profile | Offered | Lanes | Committed tx/s | p50 / p99 | View timeouts /s |
|---|---|---|---|---|---|
| `wan-far-nojitter` (150 ms, 0.5 %) | 1 000 | 1 | 209 | 52 s / 121 s | 0.36 |
| `wan-far-nojitter` | 1 000 | 4 | 959*, 1 057, 731 | 8–16 s / 27–161 s | 0.15–0.35 |
| `wan-far-nojitter` | 1 000 | 8 | 840* | 17 s / 144 s | 0.31 |
| `wan-far-nojitter`, 64 KiB fragments | 1 000 | 4 | **1 050, 1 044** | 9 s / 37–58 s | 0.17–0.25 |
| `lan`, 64 KiB fragments | 5 000 | 4 | 4 993 | 5.6 s / 8.2 s | 0 |
| `lan` | 5 000 | 1 / 4 | 5 003 / 4 968 | 5.6 s / 8.3 s (both) | 0 / 0 |
| `wan-nojitter` + BBR | 5 000 | 4 | 4 880 (BBR, 1 lane: 4 989) | 6.1 s / 15.5 s | 0.03 |

\* before the security-review fixes (per-fragment reservation, random message ids); the other
4-lane runs are after them. BBR on `wan-far-nojitter` commits 995–1 004 tx/s with no timeouts.

55. **Four lanes lift CUBIC on a lossy long link 3.5–5×, but not consistently to BBR.** Two of
    three 4-lane runs come within 10 % of the BBR result (the acceptance in the proposal's §5),
    one does not (731 tx/s, a backlog left), and views still time out where BBR has none.
    Eight lanes are no better than four. On `lan` lanes cost nothing; with BBR they cost about
    2 % throughput and double p99. Lanes stay opt-in (default 1); BBR remains the recommendation.
    **With 64 KiB fragments** (the proposal's head-of-line risk: a lane in loss recovery holds
    back less of a proposal) both 4-lane runs commit 1 044–1 050 tx/s, within 10 % of BBR, and
    `lan` is unchanged: the acceptance holds and 64 KiB is the fragment size. View timeouts
    remain (0.17–0.25/s, BBR 0) and one run left a 5 k backlog, so BBR stays the first choice;
    `--p2p-lanes=4` is for validators that cannot run it.

