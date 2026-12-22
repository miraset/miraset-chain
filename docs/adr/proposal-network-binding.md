# Proposal: Bind signatures to the network, not only the chain id

**Status**: Approved by the project owner 2026-11-29 (§10); signing, genesis, storage, RPC and
the transport prologue (D4) implemented (§11). It is not a
numbered ADR.
**Requirement**: TODO 8.5.1 (receipt authorization), the follow-up from TX:SIGN:v2
(2026-11-28), and ADR-0016 (Proposed), which lists the chain ID as an open decision.
**Amends**: the signing domains `MIRASET:TX:SIGN:v2`, `MIRASET:RECEIPT:SIGN:v2` and
`MIRASET:RECEIPT:WORKER:v2` (`src/core/types.rs`). The transport prologue is optional (§4, D4).

## 1. Problem

Since 2026-11-28, transactions and receipts are signed over
`domain ‖ chain_id (u64 BE) ‖ version ‖ fields`. The binding is a number that the operator
picks in `genesis.json`. Two networks that reuse a number and share keys accept each other's
signatures:

- **Replay.** A transfer, bond, allowance or receipt signed on network A is valid on network B.
  This needs the same `chain_id`, the same signing key, and a matching nonce (transactions)
  or an unsettled task id (receipts).
- **Likely in practice.** Every devnet defaults to `chain_id` 1337 (`NodeConfig::devnet`,
  `init_genesis`). Devnets are recreated often and reuse deterministic keys: the load generator
  derives keys from a run id, and a faucet key gets copied. A relaunched testnet is the same
  risk with real users.
- **No registry closes it.** Miraset is not an EVM chain, so chainid.network does not apply.
  Nothing else stops two operators from picking the same number.

### Finding: the current "genesis hash" does not identify the network

`GenesisConfig::state_commitment()` (`src/node/genesis.rs`, `genesis_app_entries` in
`src/node/runner.rs`) is the state commitment of the **application** entries only: accounts,
protocol parameters and epoch 0. It does not cover:

- **the chain id.** Two networks with different ids can have the same genesis hash.
- **the validator set.** Two networks with the same accounts and parameters but different
  validators also have the same genesis hash.

Recovery metadata (`validate_recovery_state`), the signing guard and the Noise prologue all
bind this hash together with the chain id, so today they are safe in practice. But signing
over this hash alone would leave the gap open between networks that share their accounts and
parameters, which is the usual case for devnets made from one template.

## 2. Proposal: a network id

Define one 32-byte **network id** that every party can compute from the genesis file (the domain is `MIRASET:NETWORK:v2`
since 2026-12-22, when the epoch rules changed):

```
network_id = SHA-256( "MIRASET:NETWORK:v1"
                    ‖ chain_id                 (u64 BE)
                    ‖ genesis_salt             (32 bytes, §3)
                    ‖ validator_set_digest     (32 bytes)
                    ‖ genesis_state_commitment (32 bytes, today's "genesis hash") )

validator_set_digest = SHA-256( "MIRASET:VALIDATORS:v1"
                              ‖ count (u32 BE)
                              ‖ for each validator sorted by public key: pubkey (32) ‖ power (u64 BE) )
```

All fields are fixed length, so the encoding is unambiguous. The validators are sorted, so the
order in the file does not matter.

Signatures then cover `domain_v3 ‖ network_id (32) ‖ version ‖ fields`:

| What is signed | Today | Proposed |
|---|---|---|
| Transactions | `MIRASET:TX:SIGN:v2 ‖ chain_id` | `MIRASET:TX:SIGN:v3 ‖ network_id` |
| Receipts, coordinator | `MIRASET:RECEIPT:SIGN:v2 ‖ chain_id` | `MIRASET:RECEIPT:SIGN:v3 ‖ network_id` |
| Receipts, worker | `MIRASET:RECEIPT:WORKER:v2 ‖ chain_id` | `MIRASET:RECEIPT:WORKER:v3 ‖ network_id` |

The `chain_id` stays in the genesis file, in `/v1/health` and in consensus messages (HotStuff
`ChainID`). It remains the readable label; the network id is what signatures bind.

## 3. Genesis salt

Two genesis files that are identical in every field describe the same network by definition,
and nothing can tell them apart. That happens when an operator relaunches a devnet from the
same template. So:

- `genesis.json` gets `genesis_salt`: 32 bytes as hex. `devnet-init` fills it from the OS RNG.
- **Existing files without a salt**: either refuse them, or treat the missing salt as 32 zero
  bytes, which is less safe but keeps old files loadable (D2).
- The salt is not a secret. It only makes each launch distinct.

## 4. Where the network id is used

1. **Signing and verification.** Use the network id everywhere `chain_id` is passed today for
   transactions and receipts:
   - execution (`BlockExecution`);
   - the parallel signature passes (`signatures.rs`);
   - admission (`check_transaction`, `ReceiptContext`);
   - the verified-signature cache digest (`canonical_digest`);
   - the load generator, `sign-transfer` and the demo.

   `MirasetApp` and `MirasetNode` would hold `network_id: [u8; 32]` where they now hold the
   chain id for signing.
2. **Startup check.** The node computes the network id from its genesis file. It stores the id
   in recovery metadata (schema version bump) and refuses a store with a different one. This
   gives one check in place of the two that cover a store today: `validate_recovery_state`
   checks chain id and genesis hash, and `GenesisConfig` separately refuses a stored validator
   set that differs from the file (`src/node/genesis.rs`).
3. **RPC.** `GET /v1/health` and `GET /v1/params` return `network_id` as hex, next to
   `chain_id`.
4. **Transport (D4, approved).** The Noise prologue binds `network_id`
   (`MIRASET:P2P:v3 ‖ network_id`). Validators of networks that share accounts and parameters
   cannot complete a handshake. Attestation and the validator set already reject such peers;
   this is defence in depth.

Validator votes are out of scope. HotStuff signs them with the chain id, and each vote names a
block hash that descends from that network's own blocks. The signing guard is already bound to
the chain, the validator key and the genesis hash.

## 5. Clients and wallets

- **Where a wallet gets the id.** A wallet must pin the network id from a published source:
  the genesis file, release notes, or a signed network manifest. Taking it from whatever RPC
  node it talks to is not enough. A hostile RPC node could hand out the id of another network
  where the user also has funds and collect a signature valid there. That risk exists today
  with `chain_id` too; the id only helps if it is pinned.
- **Tooling.**
  - `sign-transfer` replaces `--chain-id` with `--network-id <hex>` or `--genesis <file>` (it
    computes the id).
  - `scripts/devnet/transfer.sh` reads the id from the genesis volume, not from the RPC.
  - The load generator reads it from `/v1/health` (it is a test tool, and a wrong id fails
    closed).
- **Identifier for outside tools.** CAIP-2 `miraset:<chain_id>` for display. The network id is
  the strict identifier.

## 6. Alternatives considered

| Option | Pros | Cons |
|---|---|---|
| **A. Network id hash (proposed)** | One fixed-size value; commits to chain id, validators, genesis state and a salt; one change in every signing path | New concept for clients; breaking |
| B. Append today's genesis hash after the chain id | Smallest change | Inherits the gap in §1: no validators, so devnets made from one template stay replayable |
| C. Keep the numeric id; enforce uniqueness by process | No code change | Relies on operators; default 1337 and relaunches keep colliding |
| D. Recent-block reference in each transaction (like Solana's recent blockhash) | Also gives transaction expiry and replay protection across forks | Needs a lookup at signing and in execution; wallets must be online; much larger change. Can come later on top of A |

## 7. Decisions for the owner

- **D1. Approach.** A (network id) as proposed, or B or C.
- **D2. Salt.** Require `genesis_salt` (refuse old files), or default a missing salt to zeros
  (old files load and keep today's weaker uniqueness).
- **D3. Timing.** Implement now (another devnet break, one day after v2), or right before the
  first public testnet. Recommendation: now. v2 is one day old, so no external signer depends
  on it yet.
- **D4. Transport.** Also move the Noise prologue to the network id (`MIRASET:P2P:v3`), or leave
  the transport as it is.

## 8. Tests (when approved)

- **Unit tests:**
  - the network id changes with each input: chain id, salt, each validator key and power, and
    any account or parameter;
  - validator order in the file does not change it;
  - golden vectors for `network_id` and `validator_set_digest`;
  - domain prefix test with the v3 domains.
- **Admission and execution:**
  - a transaction or receipt signed for the same `chain_id` but a different network id is
    refused at admission, in block validation and in sync re-validation;
  - nothing is cached for the wrong network.
- **Startup:** a store whose recovery metadata has another network id is refused before
  voting, including a store whose accounts match but whose validators differ.
- **RPC:** `/v1/health` returns the id; `sign-transfer --genesis` matches it.
- **Devnet:** two devnets from one template, with the same `chain_id` and keys, refuse each
  other's transfers.

## 9. Migration

Breaking, like v2:
- transactions and receipts signed under v2 are refused;
- the recovery-metadata schema bumps;
- with D4, the P2P protocol bumps too;
- devnets are recreated (`docker compose down -v`);
- coordinator, worker and wallet software must sign the v3 bytes over the network id;
- `docs/rpc-v1.md` and `docs/devnet.md` get the new bytes and where to get the id.

## 10. Approval record

2026-11-29, project owner: "approve A, require salt, now, include transport; implement".

- **D1:** A, the network id.
- **D2:** the salt is required; a genesis file without `genesis_salt` (or with an all-zero
  one) is refused.
- **D3:** now.
- **D4:** the transport prologue binds the network id (`MIRASET:P2P:v3`).

## 11. Implementation (2026-11-29)

- `src/core/network.rs`: `NetworkId::derive`, `validator_set_digest`, hex and serde. Golden
  vectors computed independently (Python `hashlib`, OpenSSL key derivation).
- Signing: `MIRASET:TX:SIGN:v3`, `MIRASET:RECEIPT:SIGN:v3`, `MIRASET:RECEIPT:WORKER:v3`,
  each followed by the network id. Every verify path takes a `NetworkId`: execution, the
  parallel signature passes (block validation, leader pre-pass, sync re-validation),
  admission, and the verified-signature cache digest.
- Genesis: `genesis_salt` is a required field; `devnet-init` fills it from a CSPRNG;
  `GenesisConfig::network_id()`. `init_genesis_salted` writes the network id into recovery
  metadata. The in-process helpers without a salt (tests, the single-process demo) use
  `UNSALTED_GENESIS`; a genesis file never does.
- Storage: recovery metadata schema v2 adds `network_id`. `validate_recovery_state` compares it
  with the genesis file's (`NodeConfig::expected_network_id`, which replaces
  `expected_genesis_hash`), and the node takes the network id it signs for from the store.
  `db inspect` shows it; `db verify --genesis` checks it.
- RPC: `GET /v1/health` returns `network_id`. **Deviation from §4.3:** `GET /v1/params` is
  unchanged, because adding the field would change the shape of the parameters object that
  clients parse; the health response is enough to check the network.
- Tooling: `sign-transfer --genesis <file> | --network-id <hex>`; `scripts/devnet/transfer.sh`
  passes the genesis file (the `faucet` tool mounts `devnet-config` read-only); the load
  generator reads the id from `/v1/health`.
- Transport (D4, 2026-11-30): Noise prologue `MIRASET:P2P:v3 ‖ network_id (32)`;
  `TransportIdentity::new` takes the network id; a peer with another id fails the handshake
  (`test_other_network_fails_the_handshake`). The attestation still names the HotStuff
  `chain_id` (votes remain out of scope, §4). A v2 peer fails closed on the domain bump.
- Unchanged: the signing guard identity (chain id, validator key, genesis state commitment),
  since votes are out of scope (§4).
