# Proposal: Stripe large frames over several TCP lanes (TODO 8.4.6)

**Status**: Approved by the project owner 2026-11-28 (all three §6 decisions); implementation pending. It amends `proposal-transport-identity.md`
(approved 2026-11-12) at T5 (framing) and T6 (limits). It is not a numbered ADR.
**Date**: 2026-11-28
**Requirement**: TODO 8.4.6. Block propagation must be fast on validator hosts without TCP BBR.
The owner decision of 2026-11-26 limits validators to Linux for now and puts striping in this
item for later.

## 1. Problem (measured)

Today each validator pair uses one TCP connection in each direction. Under random loss, CUBIC
limits that connection to about MSS / RTT × 1.22 / √p. At 150 ms RTT and 0.5 % loss
(`wan-far-nojitter`) that is about 170 KB/s. A proposal of 0.2–0.5 MB arrives 1–3.6 s into a
2 s view, so 34 % of views time out. Offered 1 000 tx/s, CUBIC commits 237 tx/s and BBR commits
995–1 004 (`docs/performance-baseline.md` finding 46).

Two other levers were checked and ruled out:
- **Bigger socket buffers.** The congestion window is the limit, not the buffer. Setting
  `SO_SNDBUF`/`SO_RCVBUF` also turns off autotuning.
- **A separate connection for block sync.** It does not speed up the proposal itself.

The Mathis bound holds per connection, so N parallel connections carry about N times as much
under the same loss. A single large frame only benefits if its bytes are spread over those
connections.

## 2. Design

### S1. Lanes

- A validator pair has `p2p_lanes` outbound connections per direction (default 1; range 1..=16).
- Each lane is a full T1–T4 session: its own Noise `XX` handshake, attestation and keys. A
  compromised lane is no worse than a compromised connection today.
- Every lane is a separate TCP connection. Each one has keepalive, `TCP_USER_TIMEOUT` and
  reconnect backoff, as now.

### S2. Lane identity in the handshake

- The initiator's third handshake payload grows by one byte, `lane: u8`, after the attestation.
  The payload is encrypted and bound to the handshake transcript, so a man in the middle cannot
  change it.
- The responder accepts `lane < p2p_lanes` and keeps one authenticated inbound connection per
  `(validator, lane)` instead of per validator. A new connection still replaces the old one on
  the same slot, so a restarted peer reconnects at once (as today).
- `max_inbound_per_peer` (T6) becomes `p2p_lanes`.
- The prologue domain becomes `MIRASET:P2P:v2`. A node of the old version then fails the
  handshake cleanly instead of misreading frames, and all validators of a chain must upgrade
  together.

### S3. Fragments (amends T5)

- A message larger than `STRIPE_THRESHOLD` (64 KiB, one Noise chunk) is split into fragments of
  at most `FRAGMENT_BYTES` (256 KiB in the draft; **64 KiB after measurement**, see §8). Smaller messages, such as votes and new-view messages, are
  one fragment, so their latency does not change.
- Each lane carries frames in the T5 layout (`u32 length ‖ encrypted chunks`, inside that lane's
  Noise session). The plaintext of a frame is a fragment:
  `message_id u64 ‖ index u16 ‖ count u16 ‖ total_length u32 ‖ bytes`.
- `message_id` is a per-sender counter, unique per peer for the process lifetime. A restart
  creates new sessions, so ids cannot be confused across restarts.
- **Sender.** The fragments of a message go into one shared queue per peer. Each lane's writer
  thread takes the next fragment when its socket accepts more. A lane that is recovering from
  loss writes slowly and so takes fewer fragments, which balances load without measuring the
  lanes. Messages are queued in arrival order, so a later small message can overtake an
  unfinished large one only through another lane. That is intended: a vote is not stuck behind
  a proposal.
- **Receiver.** Each lane's reader verifies and decrypts as now, then hands fragments to a
  per-peer reassembly table keyed by `message_id`. A message is delivered when its fragments are
  complete.

### S4. Bounds and failure (amends T6)

- **Budget.** The first fragment reserves `total_length` against the per-peer and global inbound
  budgets (as frames do today), so reassembly memory is bounded exactly as now. Any of the
  following closes the offending lane (rejection `bad_fragment`):
  - a later fragment that disagrees with `count` or `total_length`;
  - an index out of range or a duplicate;
  - a `total_length` above `max_frame_bytes`.
- **Timeout.** An incomplete message is dropped `REASSEMBLY_TIMEOUT` (default 10 s, equal to
  `inbound_idle_timeout`) after its first fragment, and its reservation is returned. A lane
  that breaks mid-message loses that message, as a broken connection does today. Consensus
  already tolerates lost messages.
- **Limits.** At most `MAX_PARTIAL_PER_PEER` (8) incomplete messages per peer. More close the
  newest lane.

### S5. Ordering

Messages from one peer can now be delivered out of order: a small message can finish before a
large one that started earlier. HotStuff-rs assumes an asynchronous network and already sees
reordering across peers. Within one peer, the replica handles each message on its own: a vote
for an unknown block and an early proposal are processed as they would be if delayed. The
review must confirm this against the vendored library before implementation (open check O1).

## 3. Alternatives

| Option | Why not (now) |
|---|---|
| QUIC with BBR in user space (quinn) | Considered on 2026-11-26 and not chosen: a new transport, authentication layered over QUIC or TLS, and an experimental BBRv1. |
| Whole messages round-robin over N lanes | Does not speed up a single proposal, which is the measured problem. |
| Forward error correction over UDP | A new transport and congestion control of our own. Out of scope. |
| Smaller proposals (transaction hashes plus mempool gossip) | A different protocol change (gossip is not approved; TODO 8.4.1). Complementary, not a replacement. |

## 4. Costs and risks

- **Code.** About 400–600 lines plus tests in `src/network/` (lanes in `tcp.rs`, slots in
  `inbound.rs`, a new `fragments.rs`), and the handshake payload in `noise.rs`.
- **Fairness.** N CUBIC flows take about N shares of a shared bottleneck. That is acceptable on
  validator links, and `p2p_lanes` stays 1 by default.
- **Head of line.** A message finishes when its last fragment arrives. The shared queue keeps a
  slow lane from holding more than one fragment in flight, so the cost is at most one fragment
  over a slow lane (256 KiB at 170 KB/s is about 1.5 s worst case). The measurement must show
  whether a smaller `FRAGMENT_BYTES` is needed.
- **Connections.** 5 validators × N lanes × 2 directions: 80 sockets per node at N = 8.
- **Compatibility.** Breaking at the transport level (prologue v2). There is no change to
  blocks, state or genesis.

## 5. Tests and acceptance

- **Unit tests.** Fragment split and join, including boundary sizes 64 KiB ± 1 and the maximum
  frame. Duplicate, missing, out-of-range and disagreeing fragments are refused. The reassembly
  timeout returns the budget. The partial-message cap holds. Two lanes cannot use the same slot.
- **Adversarial tests** (`tests/transport_auth.rs`). A lane byte out of range is refused. Old
  `v1` peers are refused at the handshake. A fragment flood within the budget cannot grow
  memory beyond it.
- **Devnet.** `wan-far-nojitter` with CUBIC at 1 000 tx/s, with `p2p_lanes` 1, 4 and 8, two runs
  each.
  - **Accept** if the best N commits within 10 % of the BBR result (995–1 004 tx/s) with no
    increase in view timeouts on `lan`.
  - Also run `wan-nojitter` with BBR and N = 4, to show that lanes do not hurt hosts with BBR.

## 6. Decisions needed

1. Approve S1–S5, with fragment layout, prologue v2 and lane byte as above.
2. Approve the default `p2p_lanes = 1` (opt-in), or name a default to adopt after measurement.
3. Approve the acceptance criterion in §5 (within 10 % of BBR on `wan-far-nojitter`).

## 7. Open checks before implementation

- O1. Confirm in `lib/hotstuff_rs` that out-of-order delivery from one peer is safe and does
  not cost liveness: proposal or vote before its parent, and sync responses.
- O2. The inbound pending-handshake caps (16 in total and 4 per source IP,
  `src/network/inbound.rs`) refuse N > 4 lanes dialled at once from one validator. Lanes must be
  dialled one after another (each waits for the previous handshake), or the per-IP cap must
  scale with `p2p_lanes`. The proposal is to dial in sequence: it keeps the pre-authentication
  bound unchanged.

## 8. Approval record (2026-11-28)

| # | Decision |
|---|---|
| 1 | S1–S5 approved: lanes, lane byte in the handshake payload, prologue `MIRASET:P2P:v2`, fragments, bounds, ordering. |
| 2 | `p2p_lanes` defaults to 1 (opt-in); a recommended N follows the measurement. |
| 3 | Acceptance as in §5: the best N within 10 % of the BBR result on `wan-far-nojitter`. |

### Implementation and measurement (2026-11-28)

Implemented in `src/network/{fragments,outbound,inbound,tcp,noise}.rs`. Every message is
fragmented (also with one lane), so the framing is uniform. Security review changes from the
draft: each fragment reserves its own bytes before its body is read (not the announced length);
incomplete messages also expire while a reader waits for budget and are cleared when the
peer's last lane closes; beyond 8 incomplete messages the oldest is evicted (not the lane
closed); message ids start at a random value. Lanes dial 100 ms apart (O2), and when no lane is
connected they dial on demand as the single connection did. `FRAGMENT_BYTES` is 64 KiB: with
256 KiB, 4 lanes committed 959, 1 057 and 731 tx/s on `wan-far-nojitter` with CUBIC (BBR:
995–1 004); with 64 KiB, 1 050 and 1 044, and `lan` unchanged (`docs/performance-baseline.md`
finding 55). Acceptance (§5) met; BBR stays the first choice, because view timeouts remain.

