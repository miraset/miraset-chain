# 01 — Architecture (proposed target)

> Status: model of the **Proposed** ADR-0016 direction, not the accepted
> ADR-0013 (Sui) architecture. Treat as a design target, not a deployed
> system. Sources cited per section.

## 1. Two-layer mental model

```
┌────────────────────────────────────────────────────────────────────────┐
│  CONSENSUS LAYER  (HotStuff, permissioned, MIRASET-operated)            │
│  - Ordering + finality of authorized state transitions                  │
│  - Validator set admitted by master account                             │
│  - Does NOT execute inference, does NOT verify model correctness        │
└────────────────────────────────────────────────────────────────────────┘
                                 ▲  finalized blocks / events
                                 │  (receipt_hash anchors, EpochBatch roots,
                                 │   validator-registry transitions)
┌────────────────────────────────────────────────────────────────────────┐
│  RESOURCE/WORK LAYER  (PoCC, on workers + control plane)                │
│  - Capacity: VRAM_avail × uptime heartbeats (observed off-chain)        │
│  - Compute:  verified output tokens (signed receipts + challenge win)   │
│  - Self-reports are evidence, not trust                                 │
└────────────────────────────────────────────────────────────────────────┘
```

PoCC is **not** a consensus mechanism. HotStuff orders/finalizes; PoCC
describes resource economics. A receipt hash proves authorship + accounting,
not correct inference (`SOW.md:93`, `ADR-0016:44`,
`knowledge-sources.md` "PoCC terminology correction").

## 2. Component map (full)

```
                         ┌─────────────────────────────────────────┐
                         │ Customer                                │
                         │ - Web app / Wallet-CLI / Future agent   │
                         │ - Holds MSR-C address (msrc1…) + credits│
                         └───────────────┬─────────────────────────┘
                                         │ HTTPS / SSE  (customer path)
                                         ▼
        ┌────────────────────────────────────────────────────────────┐
        │ MIRASET OPERATOR PLANE (off-chain, MIRASET-run)             │
        │                                                              │
        │  ┌──────────────┐   ┌──────────────┐   ┌────────────────┐    │
        │  │ Website +    │   │ Control      │   │ Scheduler /    │    │
        │  │ Customer API │──▶│ plane: Auth, │──▶│ job dispatch / │    │
        │  │ Checkout     │   │ Credit       │   │ assignment sig │    │
        │  └──────┬───────┘   │ ledger,      │   └───────┬────────┘    │
        │         │           │ Reservations,│           │ signed      │
        │         │           │ Outbox       │           │ assignment  │
        │         ▼           └──────┬───────┘           ▼             │
        │  ┌──────────────┐          │           ┌────────────────┐    │
        │  │ AiFinPay     │          │ receipts  │ Worker         │    │
        │  │ adapter +    │          │ ◀─────────│ protocol (gRPC │    │
        │  │ Payment      │          │           │ over HTTP/2/TLS│    │
        │  │ verifier     │          │           │ outbound only) │    │
        │  └──────┬───────┘          │           └────────┬───────┘    │
        │         │ verified event   │                    │            │
        │         ▼                  │                    ▼            │
        │  ┌──────────────┐          │           ┌────────────────┐    │
        │  │ Credit       │◀─────────┘           │ Receipt /     │    │
        │  │ ledger       │  idempotent grant +  │ evidence      │    │
        │  │ (MSR-C)      │  debit + reservation │ store         │    │
        │  └──────────────┘                      └────────┬───────┘    │
        │                                                  │            │
        │  ┌──────────────┐   ┌──────────────┐            │            │
        │  │ Benchmark /  │   │ Abuse /      │            │            │
        │  │ fraud        │   │ blacklist    │            │            │
        │  │ service      │   │ registry     │            │            │
        │  └──────┬───────┘   └──────────────┘            │            │
        │         │ evidence + challenge                  │            │
        └─────────┼────────────────────────────────────────┼───────────┘
                  │                                        │
                  │       authorized transitions           │
                  ▼                                        ▼
        ┌────────────────────────────────────────────────────────────┐
        │ MIRASET PRIVATE HOTSTUFF CHAIN  (consensus layer)           │
        │                                                              │
        │  ┌──────────────┐  ┌──────────────┐  ┌────────────────┐      │
        │  │ Validators   │  │ Validator    │  │ State / events │      │
        │  │ (n ≥ 5,      │  │ registry     │  │ - EpochBatch   │      │
        │  │  n = 3f+1)   │  │ (master      │  │ - ReceiptAnchor│      │
        │  │  HotStuff    │  │  account)    │  │ - Worker bond  │      │
        │  │  3-chain     │  │              │  │ - Reward dist  │      │
        │  │  commit      │  │              │  │ - Slashing     │      │
        │  └──────┬───────┘  └──────────────┘  └────────┬───────┘      │
        │         │                                     │              │
        └─────────┼─────────────────────────────────────┼──────────────┘
                  │ finalized events                    │
                  ▼                                     ▼
        ┌────────────────────────────────────────────────────────────┐
        │ Indexer + Reconciliation                                    │
        │ - Query views from finalized chain events                   │
        │ - Reconcile chain vs credit ledger vs payment vs jobs       │
        │ - Read model for API/balances/usage history                 │
        └────────────────────────────────────────────────────────────┘
                  ▲
                  │ signed usage + benchmark events
        ┌─────────┴───────────────────────────────────────────────────┐
        │ PRODUCER WORKER (provider machine, separate from validator) │
        │  ┌──────────────┐  ┌──────────────┐  ┌────────────────┐      │
        │  │ Worker       │  │ Inference    │  │ Benchmark      │      │
        │  │ runtime +    │  │ backend      │  │ runner         │      │
        │  │ signing id   │  │ (Ollama/...) │  │ (challenge +   │      │
        │  │              │  │              │  │  periodic)     │      │
        │  └──────────────┘  └──────────────┘  └────────────────┘      │
        └──────────────────────────────────────────────────────────────┘
```

## 3. Component responsibility table

| Component | Responsibility | Runs on | Key constraint |
|---|---|---|---|
| Customer app / wallet-CLI | Submit inference, view usage, sign requests | Customer device | Web path requires no wallet install (`ADR-0016:37`) |
| Website + Customer API | Account, checkout, tier selection, stream relay, usage | MIRASET | Paid-only, no free tier (`ADR-0006`) |
| AiFinPay adapter + verifier | Verify authenticated final payment event, idempotent grant | MIRASET | Browser redirect/screenshot is **not** payment evidence (`ADR-0016:38`) |
| Credit ledger | Inference credits (non-transferable), MSR-C keyed | MIRASET | Credits ≠ MIR; not a chain token balance (`ADR-0017`, `architecture_overview.md:69`) |
| Control plane | Auth, reservation, receipt validation, outbox | MIRASET | Inference must not wait for a block (`ADR-0016:54`) |
| Scheduler | Tier/VRAM/model-aware worker selection, retry policy | MIRASET | Coordinator assignment signed to prevent spoofed jobs (`REWARDS.md:274-276`) |
| Worker protocol adapter | Authenticated outbound gRPC/HTTP-2/TLS to workers | MIRASET | Worker-initiated outbound; residential providers need no inbound port (`architecture_overview.md:115`) |
| Receipt / evidence store | Durable receipts, benchmark evidence, dispute records | MIRASET | Signatures prove attribution, not correctness (`architecture_overview.md:145`) |
| Benchmark / fraud service | Periodic + risk-triggered challenges, tier eligibility | MIRASET + worker | Not once per block; ban requires its own evidence+appeal (`ADR-0016:44,56,79`) |
| Abuse / blacklist registry | Evidence-based restriction, appeal, retention limits | MIRASET | No permanent bans on IP/MAC/serial alone (`ADR-0016:45`) |
| Producer worker | Advertises capacity, executes inference, signs receipts | Provider machine | Worker key ≠ validator key even if same operator (`ADR-0016:42`) |
| Inference backend | Pinned model/runtime, GPU control | Provider machine | Distinct process from chain node (`architecture_overview.md:73`) |
| HotStuff validators | Consensus voting, deterministic state transitions | MIRASET + admitted operators | n ≥ 5 for crash-fault liveness; `n = 3f+1` for safety (`ADR-0003`, `ARCHITECTURE.md` R06) |
| Validator registry / master account | Admit/remove validators, audit membership history | MIRASET governance | Master key must be threshold/HSM custody; cannot sign customer jobs (`architecture_overview.md:129`) |
| Chain state / events | EpochBatch, ReceiptAnchor, bond, reward, slash records | Chain | Only `receipt_hash` + minimal indexes on-chain (`REWARDS.md:283-285`) |
| Indexer / reconciliation | Query views; reconcile chain vs app ledger | MIRASET | Chain data is authoritative for chain state, not for billing facts (`architecture_overview.md:147`) |

## 4. Roles vs identities (must remain separate)

```
Role            Identity                  Can do                       Cannot do
─────────────── ───────────────────────── ──────────────────────────── ──────────────────────────────
Consumer        MSR-C (msrc1…)            Buy credits, run inference   Be a validator, receive MIR
Producer        Worker key (separate)     Execute jobs, sign receipts  Finalize blocks, vote
Validator       Validator key (BLS/Ed)    Vote, propose, sign QC       Sign customer jobs/receipts
Master account  Registry admin key        Admit/remove validators      Bypass quorum, sign routine tx
Operator staff  Per-service credentials   Run services they own        Hold master key by default
```

One organization may run several roles but **must** use distinct keys,
credentials, and processes (`architecture_overview.md:87`).

## 5. Trust boundaries

```
Untrusted until validated            Trusted only after verification
─────────────────────────────────    ─────────────────────────────────
Network inputs, RPC callers          Finalized chain history (post-3-chain)
Peers (even authenticated TLS)       Validator-set membership (registry-signed)
Worker self-reports                  Receipts (only after challenge window closes)
Payment webhooks/redirects           Credit grants (only after idempotent verified event)
Restored files / backups             Safety state (only after durability ack before vote)
Benchmark results                    Tier eligibility (only after policy review)
```

A peer's TLS/Noise identity is **not** a consensus authorization
(`SECURITY.md` "Assets and trust boundaries"). Workers are not validators.

## 6. Data placement boundary

| Data | Primary location | On-chain? |
|---|---|---|
| Payment evidence, credit ledger, reservations, refunds | MIRASET durable DB | No |
| Prompts, outputs, job payloads | Encrypted app/worker path; explicitly approved storage only | **No plaintext on-chain** (`architecture_overview.md:144`, `ADR-0001`) |
| Worker receipts (full payload) | Receipt/evidence store | Only `receipt_hash` anchored (`REWARDS.md:283`) |
| Benchmark details | Evidence store | Approved commitments only |
| Validator registry, protocol state, EpochBatch roots | Chain state | Yes |
| Job search/usage views | Indexer (derived) | No (read model) |

## 7. Cryptography in use

Per `ADR-0008` (Accepted) and engineering ADR-0003 + transport proposals:

- **Ed25519** — transactions, worker signatures, customer (MSR-C) signatures.
- **BLS12-381** — validator aggregate signatures / QC threshold.
- **Blake3** — hashes (`receipt_hash`, `state_root`, block payload hash).
- **Noise XX** — authenticated validator peer transport, static key attested
  by validator key, bound to `chain_id` + genesis + network id
  (`proposal-transport-identity.md`, `proposal-network-binding.md`).
- Domain-separated signing tags: `MIRASET:TX:v1`, `MIRASET:RECEIPT:v1`,
  `MIRASET:BLOCK:v1`, `MIRASET:STATE:v1`, plus `MIRASET:P2P:v3` prologue
  (`ARCHITECTURE.md` R03, `proposal-network-binding.md`).

## 8. What is implemented today vs proposed

| Area | Implemented (experimental) | Proposed target |
|---|---|---|
| HotStuff node | `miraset-chain` multi-node test mode, 3-chain commit, vendored `hotstuff_rs` 0.4.0 with patches | Production-grade consensus, dynamic admission, recovery |
| Storage | `MemKVStore`, `RedbKVStore` (durable) | RocksDB-style production adapter, atomic schema migration |
| Network | `ChannelNetwork`, `TcpNetwork`, Noise XX transport | Hardened peer transport with striping, network id binding |
| Worker / wallet | Local wallet/CLI, worker flows in repo | Paid customer API, versioned worker protocol, tier admission |
| Payments / credits | ADR-0014 records AiFinPay choice; not integrated | Verified payment contract, idempotent MSR-C credit grant |
| Rewards / slashing | Formulas in `REWARDS.md`; not implemented on-chain | Per-epoch batched settlement, dual-bond slashing, 60/40 split |
| Validator admission | Static configured roster | On-chain registry transition, master-account authority |

Source: `architecture_overview.md:152-159`, `ARCHITECTURE.md` R03–R12 table,
engineering ADR-0003/0004.

## 9. Known liveness/safety constraints from engineering ADRs

- **3-chain commit** requires three consecutive valid blocks on a branch
  (`ADR-0003:57`). Proposed ADR-0004 (fast-path) would allow 2-chain commit at
  supermajority but is **Proposed**, not accepted.
- **n ≥ 5 for crash-fault liveness**: equal-power 4-validator set halts
  finality if any one is down (`ARCHITECTURE.md` R06).
- **Liveness ≠ safety**: safety holds up to `f` Byzantine in `n = 3f+1`;
  liveness only after stabilization, not under arbitrary partition
  (`SECURITY.md`).
- **Dynamic validator-set updates disabled** until on-chain transition proof
  + activation boundary are approved (`ARCHITECTURE.md` R08).
