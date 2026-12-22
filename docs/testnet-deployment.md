# Testnet deployment guide (real hosts)

Status: Draft operational runbook for an experimental 5-validator MIRASET testnet.
Traceability: `miraset-chain-hardening`

This guide is a **host-level runbook**, not a production settlement deployment.
It adapts the local Docker devnet in [`docs/devnet.md`](devnet.md) to real servers.
It covers the minimum viable path: 5 Linux hosts, static validator set, static
public IPs, no orchestrator (Ansible/Kubernetes) required.

> **Constraint:** ADR-0016 is still Proposed. Run this only as an experimental
> permissioned testnet. Do not expose it as production settlement or a public
> permissionless network.

---

## 1. What you need

### 1.1 Hardware per validator

| Component | Minimum | Recommended |
|---|---|---|
| CPU | 2 cores x86_64/ARM64 | 4 cores |
| RAM | 4 GiB | 8 GiB |
| Disk | 50 GiB SSD | 100 GiB NVMe |
| Network | 100 Mbps symmetric, public static IP | 1 Gbps, <20 ms inter-validator RTT |

### 1.2 Operating system

- **Linux only** (owner decision 2026-11-26). The node warns on other OSs.
- Recommended: Debian 12 / Ubuntu 22.04 LTS / RHEL 9.
- Kernel with `tcp_bbr` available (see §6.2).

### 1.3 Hosts

- Exactly **5 validator hosts**. 4 equal-stake validators cannot tolerate one
  failure and keep finalizing; 5 can (4-of-5 quorum).
- One **operator/admin station** with SSH access to every validator and the
  ability to build the Docker image or copy a release binary.
- One or more **RPC/client hosts** (can be the operator station). They only need
  TCP access to the RPC ports.

### 1.4 Network topology

| Port | Protocol | Used by | Notes |
|---|---|---|---|
| `9948` | TCP P2P | validators ↔ validators | Must be reachable from every other validator. NAT/port-forward acceptable if stable and the external address is listed in `genesis.json`. |
| `8545` | TCP HTTP RPC | clients ↔ validators | Bind to localhost + reverse proxy, or to a private interface. Do not expose raw RPC to the public internet. |
| `22` | SSH | operator ↔ hosts | For deployment and maintenance only. Restrict to the operator station / bastion. |

Validators discover each other by static bootstrap addresses in `genesis.json`.
There is no peer discovery in the current code.

---

## 2. Build the binary / image

Two supported paths. Use **A** for reproducible container deployments; use **B**
for hosts where Docker is not allowed.

### 2.A Docker image

From a checkout of this repository:

```bash
git checkout <approved-tag-or-commit>
scripts/lint.sh               # mandatory: rustfmt + clippy, must pass
docker build -t miraset-chain:testnet .
```

The image exposes `miraset-chain` as `ENTRYPOINT` and runs as user `miraset`
(UID 10001).

### 2.B Static Linux binary

```bash
scripts/lint.sh
RUSTFLAGS='-C target-feature=+crt-static' cargo build --release --locked --bin miraset-chain
```

Copy `target/release/miraset-chain` to each host (for example with `rsync` over
SSH). The binary needs no dynamic Rust libraries but still needs glibc for
`libc` and `libssl` for `snow`/Noise if not statically linked; test the chosen
build on one host before mass-copying.

---

## 3. Generate genesis and keys

Do this **once on the operator station**, in an offline or at least non-validator
environment if possible. The resulting files are distributed to hosts in §4.

### 3.1 Generate keys

The simplest path is `devnet-init`, which writes every key and a matching `genesis.json` in one
step (no-op if a genesis file already exists). With `--keys-dir` each key gets its own
directory, so each host or container mounts only its own:

```bash
mkdir -p testnet-keys testnet-config
docker run --rm \
  -v "$(pwd)/testnet-keys:/keys" -v "$(pwd)/testnet-config:/config" \
  miraset-chain:testnet \
  devnet-init --out /config --keys-dir /keys --validators 5 --chain-id 100001 \
    --p2p-addr-template 'node{i}.example.com:9948'
```

Or use a local build with the same flags. You should now have:

```text
testnet-keys/
  node0/node0.key ... node4/node4.key    validator keys (hybrid Ed25519 + ML-DSA-65 seeds)
  faucet/faucet.key                      account keys (hybrid Ed25519 + ML-DSA-65 seeds)
  coordinator/coordinator.key
  governance/governance.key
testnet-config/
  genesis.json
```

Keys made one at a time: `miraset-chain keygen --out <file>` for a validator (print its key
with `pubkey --key-file`), `miraset-chain keygen --account --out <file>` for an account,
coordinator or governance key (print its address and public key with `address --key-file`).

> **Key custody rule:** each validator host must mount or hold **only its own
> key**. The faucet, coordinator and governance keys must not land on any
> validator. The validator private key must never leave its host once placed.

### 3.2 Create genesis.json

`devnet-init` already wrote one. To write it by hand, use the shape in
[`scripts/testnet/genesis.json.example`](../scripts/testnet/genesis.json.example) and a strong,
unique `genesis_salt` (64 hex chars, not all zeros). The `network_id` is derived from
`chain_id`, `genesis_salt`, validator set and genesis state; every node computes the same id
from the same file. All hex is lowercase.

| Field | Value |
|---|---|
| `validators[].pubkey` | validator hybrid public key, 3 970 hex characters (`miraset-chain pubkey --key-file`) |
| `accounts[].address` | account address, 64 hex characters: the SHA-256 hash of the account's hybrid public key (`address` field of `miraset-chain address --key-file`), not the key |
| `protocol.coordinators`, `protocol.governance` | hybrid public keys, 3 970 hex characters each (`pubkey` field of `miraset-chain address --key-file`); never a validator key, nor one whose Ed25519 half is a validator key |
| `protocol.fee_base`, `protocol.fee_per_byte` | protocol minimum fee: a transaction pays at least `fee_base + fee_per_byte × its encoded size`; validators enforce it. Values come from economics; 0 leaves fees unpriced |

Accounts, authorities (since 2026-12-05) and validators (since 2026-12-06) use hybrid
Ed25519 + ML-DSA-65 keys; see
[`rpc-v1.md`](rpc-v1.md#accounts-and-signatures). The node checks the file when it starts and
refuses a malformed one.

> **Important:** changing `genesis.json` after any node has started invalidates
> every database. For a fresh testnet, generate a new salt and keys; do not
> reuse a previous devnet genesis.

### 3.3 Distribute genesis and keys

Use a secure channel (SCP, Ansible Vault, or a secrets manager). The matrix:

| File | Goes to | Permissions |
|---|---|---|
| `genesis.json` | every validator + clients | 0644 |
| `nodeN.key` | validator host N only | 0600, owner `miraset` |
| `faucet.key` | faucet/loadgen station only | 0600 |
| `coordinator.key` | coordinator/loadgen station only | 0600 |
| `governance.key` | governance operator only | 0600 |

Never copy a validator key to a second host, not even as a standby: two processes
with one key can double sign. There is no high-availability mode for a single
validator; the network tolerates one of five being down.

To keep the key out of the network-facing process, run the signer process **on the
same host and as the same user**
([`scripts/testnet/remote-signer.service`](../scripts/testnet/remote-signer.service)):
the validator starts with `--remote-signer <socket path>` and no `--key-file`. The
Unix socket does not work across hosts, and the signer refuses other users. See also [`docs/devnet.md`](devnet.md) § Starting and maintaining a
validator.

---

## 4. Start validators

### 4.1 Per-host preparation

On every validator host:

1. Create the `miraset` user if using the binary directly:

```bash
sudo useradd --system --uid 10001 --home-dir /var/lib/miraset miraset
sudo mkdir -p /var/lib/miraset /var/lib/miraset-guard /var/lib/miraset-key
sudo chown -R miraset:miraset /var/lib/miraset /var/lib/miraset-guard /var/lib/miraset-key
sudo chmod 700 /var/lib/miraset-key /var/lib/miraset-guard
```

2. Create the config directory and copy the host's key and `genesis.json`:

```bash
sudo mkdir -p /etc/miraset
sudo install -o miraset -g miraset -m 600 node0.key /var/lib/miraset-key/node0.key
sudo install -o miraset -g miraset -m 644 genesis.json /etc/miraset/genesis.json
```

3. Tune TCP and apply a host firewall (mandatory, see `docs/devnet.md` § Known
limitations):

```bash
# Persist across reboots
sudo sysctl -w net.ipv4.tcp_slow_start_after_idle=0
# Optional but strongly recommended
sudo modprobe tcp_bbr
sudo sysctl -w net.ipv4.tcp_congestion_control=bbr
```

Then run the included firewall script. Edit `VALIDATOR_PEERS` to the IP addresses
of the other four validators and `RPC_NETS` to the networks that may use RPC:

```bash
sudo VALIDATOR_PEERS="node1-ip node2-ip node3-ip node4-ip" \
  RPC_NETS="10.0.0.0/8" \
  scripts/testnet/firewall.sh
```

The script is at [`scripts/testnet/firewall.sh`](../scripts/testnet/firewall.sh). It covers
IPv4 and IPv6 and can be run again after a change. Ports published by Docker (`-p`) bypass
it; use `--network host`. The rules do not survive a reboot unless you persist them
(for example with `netfilter-persistent save`).

4. Create an RPC API key per client that may submit. The command prints the token
(hand it over securely, never log it) and the line for the key file, which holds
only the token's hash:

```bash
miraset-chain rpc-key --name faucet
sudo install -o root -g miraset -m 640 rpc-keys /etc/miraset/rpc-keys
```

### 4.2 Docker path

Run on each host, substituting `nodeN` and the correct public hostname/IP:

```bash
sudo docker run -d --name miraset-node0 \
  --restart no \
  --ulimit nofile=65536:65536 \
  --sysctl net.ipv4.tcp_slow_start_after_idle=0 \
  --network host \
  --cap-drop ALL --security-opt no-new-privileges \
  --health-cmd 'curl -fsS http://127.0.0.1:8545/livez' \
  -v /etc/miraset/rpc-keys:/etc/miraset/rpc-keys:ro \
  -v /etc/miraset/genesis.json:/devnet/genesis.json:ro \
  -v /var/lib/miraset-key/node0.key:/var/lib/miraset-key/node0.key:ro \
  -v /var/lib/miraset:/var/lib/miraset \
  -v /var/lib/miraset-guard:/var/lib/miraset-guard \
  miraset-chain:testnet \
  start \
    --key-file=/var/lib/miraset-key/node0.key \
    --genesis=/devnet/genesis.json \
    --data-dir=/var/lib/miraset \
    --signing-guard=/var/lib/miraset-guard/signing-guard.redb \
    --p2p-addr=0.0.0.0:9948 \
    --rpc-addr=127.0.0.1:8545 \
    --rpc-api-keys=/etc/miraset/rpc-keys \
    --rpc-read-rate=50
```

The container runs as UID 10001: the mounted key, data and guard directories must
belong to it and `rpc-keys` must be readable by it. `--restart no` keeps a node that
stopped on a safety halt (exit code 3) down for inspection; Docker cannot exempt one
exit code. Without `--rpc-api-keys` anyone who reaches the RPC may submit, and without
`--rpc-read-rate` reads are unlimited; the node warns about both.

Use `--network host` so the P2P port is on the host interface. If host networking
is not available, publish `-p 0.0.0.0:9948:9948` instead, but verify that other
validators can reach the advertised address. Bind RPC to `127.0.0.1:8545` and
put nginx/traefik with TLS in front of it for clients. An nginx example is at
[`scripts/testnet/nginx-rpc.conf`](../scripts/testnet/nginx-rpc.conf); install
it under `/etc/nginx/sites-available/` and reload nginx.

### 4.3 Binary path

```bash
sudo -u miraset /usr/local/bin/miraset-chain start \
  --key-file=/var/lib/miraset-key/node0.key \
  --genesis=/etc/miraset/genesis.json \
  --data-dir=/var/lib/miraset \
  --signing-guard=/var/lib/miraset-guard/signing-guard.redb \
  --p2p-addr=0.0.0.0:9948 \
  --rpc-addr=127.0.0.1:8545 \
  --rpc-api-keys=/etc/miraset/rpc-keys \
  --rpc-read-rate=50
```

Run it under `systemd` with `Restart=on-failure` and `RestartPreventExitStatus=3`
if you want to keep safety-halted nodes stopped for inspection (recommended for a
testnet; devnet uses restart because it is a sandbox). A ready-made unit file is
[`scripts/testnet/miraset-chain.service`](../scripts/testnet/miraset-chain.service).
Copy it to `/etc/systemd/system/miraset-chain.service`, adjust the node index in
`KEY_FILE` and `Environment=RPC_ADDR` as needed, then:

```bash
sudo systemctl daemon-reload
sudo systemctl enable --now miraset-chain
```

---

## 5. Verify the network

### 5.1 Health check

The commands below reach port 8545 of each host from the operator station. With the
default `--rpc-addr=127.0.0.1:8545` that works only through an SSH tunnel; otherwise bind
the RPC to a private interface and allow the station in `RPC_NETS`.

```bash
for h in node0 node1 node2 node3 node4; do
  curl -fsS "http://$h.example.com:8545/v1/health" | jq .
done
```

Expected: every node returns `status: ok`, the same `chain_id` and `network_id`.

### 5.2 Consensus agreement and liveness

Copy `scripts/devnet/check_consensus.py` and adapt the RPC list:

```bash
python3 scripts/devnet/check_consensus.py \
  --rpc http://node0.example.com:8545,...,http://node4.example.com:8545 \
  --progress-window 30 \
  --max-lag 5
```

For automated fault testing, copy and run the host-oriented suite:

```bash
TESTNET_HOSTS="node0.example.com,node1.example.com,node2.example.com,node3.example.com,node4.example.com" \
  RPC_PORTS="8545,8545,8545,8545,8545" \
  SSH_USER=miraset \
  SERVICE_NAME=miraset-chain \
  scripts/testnet/fault_suite.sh
```

Exit 0 means no conflicting hashes and all nodes are making progress.

### 5.3 First transfer

Use the faucet key on the operator station:

```bash
miraset-chain sign-transfer \
  --genesis genesis.json \
  --key-file faucet.key \
  --to <bob-address> \
  --amount 1000000 \
  --nonce 0 \
  > signed-tx.json

curl -X POST http://node0.example.com:8545/v1/transactions \
  -H 'Content-Type: application/json' \
  -H "Authorization: Bearer $RPC_TOKEN" \
  -d @signed-tx.json
```

`--amount` is in base units: 1 MIR = 1 000 000, so this sends 1 MIR. The faucet's first transfer (nonce 0) carries its public key and registers it; later ones use
the next nonce from `GET /v1/accounts/<faucet-address>`. Wait a few seconds, then check
`/v1/blocks/latest` on several nodes to confirm the transaction landed.

---

## 6. Operational notes

### 6.1 Signing guard

`/var/lib/miraset-guard/signing-guard.redb` is **not** chain data. It records
what views the validator has signed and its lock floor. Rules:

- **Never delete it** on a validator that has ever voted.
- **Never restore an old copy** of it (that would allow double signing).
- Back up chain data (`/var/lib/miraset`) if you wish; do **not** back up the
  guard.

Wiping chain data alone and letting the node resync is safe because the guard
prevents re-signing old views.

### 6.1.1 Backup and restore of chain data

Chain data can always be rebuilt by resync from the other validators; a backup only
saves time. Stop the validator first: every `db` command refuses a database in use.

```bash
sudo systemctl stop miraset-chain
sudo -u miraset miraset-chain db verify --data-dir /var/lib/miraset --genesis /etc/miraset/genesis.json
sudo -u miraset miraset-chain db backup --data-dir /var/lib/miraset --out /var/lib/miraset/backup-$(date +%F).redb
sudo systemctl start miraset-chain
```

`backup` never overwrites, writes mode 0600 and verifies the copy. Move the file off
the host. Exit codes: 4 the database is in use, 5 it needs crash recovery (start the
validator once, or run `db compact`) or failed verification, 1 anything else.

To restore, put the backup in place as `chain.redb` and leave the guard alone:

```bash
sudo systemctl stop miraset-chain
sudo mv /var/lib/miraset/chain.redb /var/lib/miraset/chain.redb.old
sudo install -o miraset -g miraset -m 600 backup.redb /var/lib/miraset/chain.redb
sudo -u miraset miraset-chain db verify --data-dir /var/lib/miraset --genesis /etc/miraset/genesis.json
sudo systemctl start miraset-chain
```

Restore **one validator at a time** and wait until it has caught up. Rolling back more
than one of five below their locks stops finality by design; see
[`docs/devnet.md`](devnet.md#restoring-chain-data).

Validator keys have no backup command. Losing the key means losing that validator
until validator-set changes exist (TODO 8.3.3). An offline, encrypted copy is
acceptable only if it is never started while the original may still run, and only
together with the current guard.

### 6.2 TCP performance

- `tcp_slow_start_after_idle=0` is mandatory on every validator host.
- `tcp_congestion_control=bbr` is strongly recommended, especially over WAN or
  lossy links. Without BBR, CUBIC halves throughput on random packet loss and
  the chain may stall or fall behind (`docs/performance-baseline.md` finding 46).
- The current transport is one TCP stream per validator pair. Large blocks over
  high-latency lossy links may still timeout; use `--p2p-lanes=4` on every node
  as a partial workaround until transport striping is fully implemented (TODO
  8.4.6).

### 6.3 Clocks

Validator clocks must stay synchronized (NTP) within about a minute. The node
refuses live proposals stamped >10 s ahead or >60 s behind its own clock.
Attestation handshakes also need roughly minute-level agreement.

### 6.4 Logs and metrics

- Logs go to stderr. Run with `--log-format json` and `RUST_LOG=info`.
- Safety events (`SAFETY HALT`, refused votes) use target `miraset_safety` and
  are always logged at `warn`.
- `/metrics` serves Prometheus text on the RPC port. Scrape every validator.
  A starter Prometheus scrape config for real hosts is at
  [`scripts/testnet/prometheus.yml`](../scripts/testnet/prometheus.yml).
- `/livez` returns 503 with reason `halted` after a safety halt; the binary
  exits with code 3 after 5 s. For a testnet, decide per-host whether to restart
  automatically (sandbox) or page an operator (guard/chain fault investigation).

### 6.5 Upgrades

A release that does not change execution, encoding or genesis can be rolled out one
validator at a time: replace the binary, restart, wait for `/readyz`, continue.

There is no in-place path for a release that changes any of them (its notes must say
so). To redeploy with a new chain:

1. Stop all validators.
2. Generate a new `genesis.json` (new salt) and new keys.
3. Move the old chain data **and** guards away. Discard a guard only together with
   its key and chain; never start an old key without its guard.
4. Start all validators.

Do not mix old and new genesis data on different nodes.

**Check genesis before rolling out a version from 2026-12-22 or later.** The balances in
`accounts` may now add up to at most `u64::MAX / 2` (9,223,372,036,854,775,807); before, any sum up
to `u64::MAX` was accepted. A node refuses to start with a genesis above the limit, on existing
chains too, with `genesis balances must add up to at most 9223372036854775807`. Check the file every
validator uses, before stopping the first one:

```bash
python3 -c 'import json,sys; s=sum(a["balance"] for a in json.load(open(sys.argv[1]))["accounts"]); print(s, "OK" if s <= (2**64-1)//2 else "TOO HIGH: do not upgrade")' /etc/miraset/genesis.json
```

If it is too high, do not upgrade that chain. Changing the balances changes the genesis, so it needs
a new chain (the four steps above).

---

## 7. Security checklist

| Item | Required |
|---|---|
| Validator key not copied to multiple hosts | Yes |
| RPC port not exposed raw to the public internet | Yes |
| P2P port reachable only between the 5 validators | Yes (firewall the rest) |
| `miraset` user owns data/key/guard directories | Yes |
| Key file mode `0600`, directories `0700` | Yes |
| `--rpc-api-keys` and `--rpc-read-rate` set | Yes |
| Core dumps disabled (`process_hardening.rs`) | Done by the binary on Linux |
| TLS reverse proxy in front of RPC | Recommended |
| Separate faucet/coordinator/governance keys | Yes |
| Testnet labelled as experimental / not production settlement | Yes |

---

## 8. Known limitations

Copied from [`docs/devnet.md`](devnet.md) because they apply unchanged:

- Static validator set; reconfiguration is disabled (TODO 8.3.3).
- Block rate limited: heartbeat empty block at most once per second, and the
  effective limit is half of `max_view_time`.
- Max block payload 8 MiB.
- Pacemaker `consensus_epoch_length` is a genesis parameter; every timed-out
  view needs a timeout certificate and there is no timeout backoff.
- Validator set updates stall without the workarounds in ADR-0004, but ADR-0004
  is still Proposed and not required for a static testnet.
- Receipt settlement and epoch closing require a genesis coordinator and
  governance key; economics come from protocol ADRs in the external vault.

---

## 9. TODO before calling this runbook complete

- [x] Add an example `systemd` unit file and a firewall/iptables snippet.
- [ ] Add an Ansible playbook for 5-host rollout and key distribution.
- [x] Add a TLS reverse-proxy example (nginx/traefik) for RPC.
- [x] Add a Prometheus scrape config for real-host metrics (Grafana dashboard
      reuse from `scripts/devnet/observe/grafana/dashboards`).
- [x] Add a rolling-fault scenario script for real hosts (adapt
      `scripts/devnet/fault_suite.sh` for SSH instead of Docker).
- [x] Provide an example `genesis.json` matching the binary schema.
- [x] Document the signer process (same host; it is not high availability).
- [ ] Run this procedure end-to-end on 5 real hosts and record evidence.

---

## References

- [`docs/devnet.md`](devnet.md) — local Docker devnet and security model
- [`scripts/testnet/fault_suite.sh`](../scripts/testnet/fault_suite.sh) — real-host fault suite
- [`scripts/testnet/miraset-chain.service`](../scripts/testnet/miraset-chain.service) — systemd unit
- [`scripts/testnet/remote-signer.service`](../scripts/testnet/remote-signer.service) — signer unit
- [`scripts/testnet/firewall.sh`](../scripts/testnet/firewall.sh) — host firewall script
- [`scripts/testnet/nginx-rpc.conf`](../scripts/testnet/nginx-rpc.conf) — nginx TLS reverse proxy
- [`scripts/testnet/prometheus.yml`](../scripts/testnet/prometheus.yml) — Prometheus scrape config
- [`scripts/testnet/genesis.json.example`](../scripts/testnet/genesis.json.example) — genesis template
- [`docs/rpc-v1.md`](rpc-v1.md) — RPC contract and network id derivation
- [`docs/adr/0003-hotstuff-rs-consensus-engine.md`](adr/0003-hotstuff-rs-consensus-engine.md)
- [`docs/adr/0004-fast-path-finality.md`](adr/0004-fast-path-finality.md)
- [`docs/performance-baseline.md`](performance-baseline.md) — measurement findings
- [`PLAN.md`](../PLAN.md) — implementation gates
