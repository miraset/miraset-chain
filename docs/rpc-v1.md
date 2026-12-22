# Node RPC contract, version 1 (TODO 8.4.3)

**Status:** implemented on the experimental devnet node. Decisions (2026-11-11, project owner):
REST over HTTP under `/v1` only; submissions require a valid signed payload **and** a bearer
API key when the node has a key file; reads are open; per-client token-bucket rate limits (for reads opt-in).
ADR-0016 (Proposed) lists public RPC authentication and rate limits as open decisions; this
document records the engineering contract chosen for the devnet, not a production approval.

## Conventions

- JSON bodies. `/v1` handlers answer with the envelope
  `{"success": bool, "data": ..., "error": "...", "meta": {...}}` (absent fields omitted),
  except `/v1/health`, which returns its body directly. Responses produced before a handler
  runs are not enveloped: `413` and `408` (empty or plain body), and request-parsing errors
  from the framework (a body that is not valid JSON for the type: `400`/`415`/`422`; a
  non-numeric `{height}` or `{id}`: `400`), all with a plain-text body.
- **Amounts are integers in base units**, 1 MIR = 1 000 000 (10^6) of them, everywhere: balances,
  transfer amounts, fees, bonds, prepays, prices per token and reward budgets. The node's fee floor
  of 1 is one base unit.
- **Admission is not finality.** A `202` from a submission means the item is pending in *this
  node's* mempool. It is final only once a committed block includes it.
- **Each node serves its own committed state.** Reads never show pending (mempool) effects.
- Nodes do **not** share mempools: an item is proposed only when the node that admitted it
  leads a view, and a sender's pending transactions must all go to one node (see Admission).
- The RPC is plain HTTP. Put TLS in front of it whenever tokens or traffic cross a network.

## Endpoints

| Method and path | Purpose | Success |
|---|---|---|
| `POST /v1/transactions` | submit a `Transaction` signed by its sender over `domain ‖ network_id (32 bytes) ‖ version ‖ fields ‖ pubkey` (`MIRASET:TX:SIGN:v4`; see [Network id](#network-id) and [Accounts and signatures](#accounts-and-signatures)) | `202 {status: "pending", id: "<sender>:<nonce>"}` |
| `POST /v1/receipts` | submit a `ComputeReceipt` co-signed by a genesis coordinator and the worker, each over `domain ‖ network_id (32 bytes) ‖ version ‖ fields` (`MIRASET:RECEIPT:SIGN:v4` / `MIRASET:RECEIPT:WORKER:v4`; the fields include the coordinator's address; see [Network id](#network-id)) | `202 {status: "pending", id: "<task_id>"}` |
| `GET /v1/accounts/{address}` | committed balance and nonce | `200`, `404` if absent |
| `GET /v1/workers/{id}` | committed worker record | `200`, `404` |
| `GET /v1/workers/{id}/slashes` | the worker's recent slashes, oldest first, at most 32 (`MAX_SLASH_HISTORY`; older ones are dropped): `[{epoch_id, block_time_ms, amount, stake_after, unbonding_after, cause}]`, `cause` = `{kind: "governance", reason}` or `{kind: "challenge", task_id, reason}`; `amount` is 0 when an upheld challenge found nothing left to burn; a governance `reason` is 1–256 bytes. Empty list if never slashed | `200`, `404` if no such worker, `500` if the stored history does not decode |
| `GET /v1/epochs/current`, `/v1/epochs/{id}` | committed epoch. A close opens the next epoch at once, so `current` is always `Active`; the closed one is `Closing`, with `close_cursor` records settled so far, until its last block of settlement makes it `Finalized` with its `distribution`. The current `reward_budget` grows by what the closed epoch left unpaid when that happens, up to what the 600 million MIR emission cap still allows; `emission_total` of a finalized epoch is everything minted so far. `distribution.worker_rewards` lists the workers with a settled task, 0 if a penalty or leaving forfeited the reward. `unsettled_records` above 0 means damaged state | `200`, `404` |
| `GET /v1/tasks/{task_id}` | `{task_id, settled, status?}`: `status` is `submitted`, `challenged`, `settled` or `refunded`, absent for an unknown task (which on a stale node can be a false negative); `settled` is true only once paid, after its epoch closed | `200` |
| `GET /v1/blocks/latest` | `{highest_committed_block, height}` from one snapshot | `200` |
| `GET /v1/blocks/{height}` | `{height, hash, timestamp_ms, transactions, receipts}` of a committed block: proposer time (Unix ms, 0 without data) and the ids of its items in block order, transactions as `"<sender>:<nonce>"` and receipts as task ids (the ids the submit calls return); at most one 8 MiB block's worth (≈ 2.5 MB of JSON for a full block; at most 4 such reads decode at once per node, others wait within the request timeout) | `200`, `404` above the tip, `500` if the committed block cannot be read |
| `GET /v1/mempool` | `{pending_txs, pending_receipts}` on this node | `200` |
| `GET /v1/params` | genesis protocol parameters: `coordinators`, `governance` (hybrid public keys, lowercase hex), `price_per_token`, `epoch_reward_budget`, `epoch_seconds`, `consensus_epoch_length`, `fee_base`, `fee_per_byte`, `submit_window_seconds`, `challenge_window_seconds`, `max_slash_bps`, `close_records_per_block` | `200` |
| `GET /v1/allowances/{client}/{coordinator}` | `{client, coordinator, remaining}`: the stored `system:allowance` value; receipts do not read or spend it (see Admission) | `200` |
| `GET /v1/events/blocks` | Server-Sent Events, see below | `200 text/event-stream` |
| `GET /v1/health` | `{status: ok|halted, chain_id, network_id, reason?}` (not enveloped; `network_id` is 64 hex characters) | `200`, `503` when halted |

### Network id

Signatures bind a 32-byte network id, not the numeric `chain_id` (network-binding proposal,
2026-11-29). Anyone can compute it from the network's `genesis.json`:

```
network_id           = SHA-256("MIRASET:NETWORK:v2" ‖ chain_id (u64 BE) ‖ genesis_salt (32)
                               ‖ validator_set_digest (32) ‖ genesis_state_commitment (32))
validator_set_digest = SHA-256("MIRASET:VALIDATORS:v2" ‖ count (u32 BE)
                               ‖ per validator, sorted by key: hybrid pubkey (1985) ‖ power (u64 BE))
```

`genesis_state_commitment` is the state commitment of the genesis accounts, protocol parameters
and epoch 0. `miraset-chain sign-transfer --genesis <file>` computes the id. A wallet must pin
the id from the published genesis file (or another source it trusts), not from the RPC node it
talks to: a hostile node could report the id of another network where the same key holds funds.
`network_id` in `GET /v1/health` lets a client check that a node serves the pinned network.

### Accounts and signatures

Since 2026-12-05 (post-quantum proposal, `docs/adr/proposal-post-quantum-signatures.md`)
transactions and receipts carry a hybrid **Ed25519 + ML-DSA-65** signature. Both halves must
verify. Since 2026-12-06 validators use the same scheme for votes, timeouts, block
advertisements and transport attestations, signing `MIRASET:VALIDATOR:v1 ‖ message`; a
validator is identified by the Ed25519 half of its key. All hex is lowercase;
uppercase is refused.

| Item | Format |
|---|---|
| public key | `0x02 ‖ Ed25519 key (32) ‖ ML-DSA-65 key (1952)` = 1 985 bytes, 3 970 hex characters |
| signature | `0x02 ‖ Ed25519 signature (64) ‖ ML-DSA-65 signature (3309)` = 3 374 bytes; each half signs `0x02 ‖ message`, ML-DSA with context `MIRASET:PQ:v1` |
| address | lowercase hex of `SHA-256("MIRASET:ADDR:v1" ‖ public key)`, 64 characters |
| key file | 32-byte seed (hex); both keys derive from it with HKDF-SHA-256 (`miraset-chain keygen --account`, `miraset-chain address --key-file`) |

A transaction's `sender` is an address and `pubkey` is optional:

- **With `pubkey`:** the key must hash to `sender`. The first such transaction of an account that
  applies registers the key on chain, once; it cannot be replaced.
- **Without `pubkey`:** the signature is checked against the sender's registered key. Admission
  refuses it (`400`) until that key is committed, so a new account's first transaction must
  carry the key and later ones may omit it after it commits. `sign-transfer` includes the key
  at nonce 0, or always with `--include-pubkey`.

The signed bytes end with the `pubkey` field as sent (empty or hex), so adding or stripping the
key needs a new signature. A receipt names its coordinator by `coordinator` (address, signed);
`GET /v1/params` lists the coordinators' keys. The worker signs with the key registered for the
worker's owner address, which the owner's registration transaction registers.

Canonical encoding v4 (blocks, digests; `version` 4 in transactions and receipts) stores keys and signatures as raw bytes; JSON keeps hex.
A block carries its transactions and receipts in two parts: the body, with every signature
left empty, and the witness, the signatures in block order. The block hash commits to the
body, and the body to the witness through a witness root, so validators can drop the witness
of old blocks and keep a verifiable chain of blocks and transactions.
A transfer carries 5 359 bytes of key and signature in the canonical encoding (3 374 without
the key), against 96 for an Ed25519 key and signature; JSON hex doubles these.

**Fees.** A transaction must pay at least `fee_base + fee_per_byte × size`, where size is the
length of its canonical encoding, key and signature included (`GET /v1/params`; both zero
unless genesis sets them). Validators enforce this, so a block with an underpaying transaction
is invalid. The fee field has a fixed width, so a client can sign once to learn the size, set
the fee and sign again. A node may also ask for a higher floor of its own (`min_fee`). The rule
covers every transaction, system calls (allowance, worker bond, slash, epoch close) included;
receipts carry no fee. Adding the fields changed the genesis hash, and so the network id, of
every chain created before 2026-12-05.

Operational endpoints are unversioned and outside this contract: `/livez`, `/readyz`
(readiness, see `docs/devnet.md`), `/metrics` (Prometheus). They are public on the RPC port;
restrict them at the proxy if that matters.

## Freshness of reads

Every committed-state read (`accounts`, `workers`, `epochs`, `tasks`, `blocks`, `params`), found or not,
carries `meta`:

| Field | Meaning |
|---|---|
| `committed_height` | highest committed height in this node's store when the read started; the data is at least this new |
| `last_commit_age_secs` | seconds since this node last committed a block **through consensus**; absent since the process started or since a block-sync session began, until the next such commit |
| `stale` | `true` when the node may be behind the chain |
| `stale_reason` | `halted` (safety halt); `syncing` (block-sync session open); `no_commit_yet` (no consensus commit since start or since the last sync session: the node cannot yet tell it is at the tip, even if it has committed state); `commit_stale` (no consensus commit within `--ready-max-commit-age-secs`, default 30) |

Both freshness fields use the same clock and are read once. Block-sync commits never make a
node fresh: only taking part in consensus shows that it is at the tip.

A stale node keeps answering from its last committed state. Clients that need current state
read from a node with `stale: false`, or compare `committed_height` across nodes.

## Event stream

`GET /v1/events/blocks` sends:

- `event: commit_block`, data `{block_hash, timestamp_secs, tx_count, receipt_count, height}`
  (`height` omitted if it could not be read), published after the block's state is written
  (a client can read it immediately);
- `event: lagged`, data `{missed: n}`, when the client fell more than the node's buffer (1024
  events) behind. Events were dropped; re-read `/v1/blocks/latest` and the state you track.

Keep-alive comments are sent on idle streams. The stream has no request timeout.
Open streams are bounded (since 2026-11-28): at most 8 per client address (IPv4, or IPv6 /64)
and 256 per node. Above that the node answers `429` (the client's share) or `503` (the node's
pool) with `Retry-After: 5`, counted as `miraset_rpc_rejected_total{reason="event_streams_full"}`.
A slot is returned when the client closes the stream.

## Admission

Checked against this node's committed state before an item enters the mempool; cheap checks
first, the signature last. A stale node judges against old state (a nonce or settlement it has
not seen yet) and admission answers carry no freshness label: submit to nodes that report
ready (`/readyz`) or `stale: false` on reads.

| Status | When |
|---|---|
| `400` | invalid transaction: missing sender or recipient, uppercase sender, fee below the node floor (1) or below the protocol minimum for its size, nonce gap (it must equal the committed nonce or follow the sender's last pending nonce), amount + fee overflowing or above the committed balance, unsigned or forged, `pubkey` not matching `sender`, no `pubkey` while the sender has no committed key, hex not lowercase; invalid receipt: missing task or worker id, coordinator address not of a genesis coordinator key or bad coordinator signature, worker not registered with the minimum bond, its owner without a committed key, or worker signature not by that key, no client or delivery not confirmed, client is the worker's owner, no output tokens, `client_cost` or `worker_reward` not equal to `tokens_computed × price_per_token`, no open escrow covering the job; any client-chosen identifier (recipient, job, task, worker, model, hash, endpoint) over 256 bytes; system transactions: `system:allowance` with an amount or for an address that is not a genesis coordinator's, a slash or epoch close by a non-governance key or with an amount, an epoch close that does not name the current epoch, comes before `epoch_seconds` of block time or before the last receipt has left its challenge window, or while the previous epoch is still settling; a receipt whose escrow was locked in an epoch that has closed |
| `409` | already pending (duplicate), nonce already committed, task already submitted |
| `429` | the sender has 256 pending transactions, or the client account 256 pending receipts; or the client's rate limit (below), with `Retry-After` in whole seconds (at least 1) |
| `503` | mempool full (20 000 transactions, 5 000 receipts; a better-paying transaction evicts the cheapest chain tail) or the node is draining |
| `401` | key file configured and the API key is missing or unknown; `WWW-Authenticate: Bearer` |
| `413` | body over 64 KiB |
| `408` | request not completed within 10 s |

Pending items expire after 15 minutes. A sender's pending transactions are a contiguous nonce
run; block production takes each run in nonce order, ranked by the fee of its next
transaction. A transaction that passes admission but fails execution (e.g. a second transfer
the first one left unaffordable, a malformed system payload) is evicted together with the
sender's later nonces and must be resubmitted. There is no replace-by-fee.

Receipt rules are the chain's settlement rules (`ComputeReceipt` in `src/core/types.rs`, TODO
8.5.1); block execution enforces them again. A settled receipt proves that a genesis
coordinator and a bonded worker signed it and that the client paid `tokens × price` on chain;
it does not prove that the inference was correct or that anyone paid off chain (`proof_hash` is
an opaque anchor).

A client pays through a **prepaid escrow**, locked before the job runs: a transaction to
`system:escrow` whose `amount` is the prepay and whose payload is `{"job_id", "max_tokens",
"model_id", "request_hash", "assigned_worker"}`. A receipt is accepted only if its task id is an
open escrow's `job_id`, the client, model, request hash and worker match, and
`tokens × price` and the token count stay within the escrow. The task then moves through
`GET /v1/tasks/{task_id}` states:

- `submitted`: anchored, the escrow is reserved, nobody is paid yet;
- `challenged`: a `system:challenge` (`{"task_id", "reason"}`) was upheld in the challenge window.
  `HashMismatch` and `InvalidSignature` are never upheld: validators check both before they anchor a
  receipt;
- `settled` or `refunded`: the epoch closed and this job's record has been settled. A settled job
  pays the worker's owner and refunds the rest of the prepay; a challenged one refunds all of it.

The receipt must be anchored in the epoch that locked the escrow, and the work must start in it.

An open escrow without a receipt is refunded when its epoch settles, or earlier by its client with
`system:escrow_cancel` (`{"job_id"}`). The escrow does not name a coordinator: any genesis
coordinator may submit the receipt, together with the assigned worker's signature.

`system:allowance` (payload `{"coordinator": "<address, 64 hex>", "amount": n}`) is still accepted
and stored, but since the escrow rules (2026-12-14) **no receipt reads or spends it**: it does not
limit what a coordinator may charge.

A receipt admitted
for a worker that unbonds before settlement is evicted silently (the `202` was only admission).

## Access control

- `--rpc-api-keys <file>`: lines `<name> <sha256-hex-of-token>`, `#` comments; the file must not
  be group- or world-writable; it is read at start (revoke = edit and restart). Create entries
  with `miraset-chain rpc-key --name <name>`, which prints the token (a full credential: hand it
  over securely, keep it out of logs) and the file line. Clients send
  `Authorization: Bearer <token>` on both submission routes. Tokens are meant for server-side
  clients; CORS allows any origin because a bearer header is not an ambient browser credential.
- Without a key file submissions are open and the node logs a warning: devnet only.
- Rate limit per client (`--rpc-submit-rate`, default 50/s; `--rpc-submit-burst`, default
  100): per key name, or without keys per IPv4 address / IPv6 /64. Behind a reverse proxy every
  client shares the proxy's address, so use keys there. Up to 10 000 clients are tracked; others
  share one overflow bucket. The key and the rate limit are checked before the body is read: a
  `401` uses no token, every later refusal (`400`, `409`, `413`, ...) does.
- Read rate limit (opt-in since 2026-11-28; off when absent, and the node logs a warning):
  `--rpc-read-rate <per second>` and `--rpc-read-burst` (default 200) give every client a
  separate bucket for `GET /v1/...`, the event stream included: per key name when a valid key is
  sent, otherwise per IPv4 address / IPv6 /64 (a wrong key is neither refused nor exempt).
  Reads never need a key. `/livez`, `/readyz` and `/metrics` are not limited. Over the limit:
  `429` with `Retry-After`. Set it before exposing the RPC publicly; a full block's
  `GET /v1/blocks/{height}` is ≈ 2.5 MB. Like the submission limit it keys on the peer
  address, so behind a reverse proxy clients need keys to get their own bucket, and a client
  holding more than 10 000 IPv6 /64s can push new clients into the shared overflow bucket.
- `miraset_rpc_rejected_total{reason="unauthorized"|"rate_limited"|"read_rate_limited"|"event_streams_full"}` and
  `miraset_admission_rejected_total{kind, reason}` count refusals.

`loadgen` sends the token from `MIRASET_RPC_API_KEY`.

## Not in v1

Transaction lookup by hash or status, validator/stake queries, worker task lists, WebSocket
subscriptions and JSON-RPC method names from `docs/HotStuff-rs.md` §5.9 are not implemented;
they are added only when the approved scope needs them. Breaking changes require `/v2`.
