#!/usr/bin/env bash
# Rolling fault suite for a 5-validator MIRASET testnet on real Linux hosts.
# Runs the same scenarios as scripts/devnet/fault_suite.sh but over SSH instead
# of docker compose. Assumes every validator is managed by systemd as
# `miraset-chain@nodeN` or any other systemd unit name the operator sets.
#
# Usage:
#   TESTNET_HOSTS="node0.example.com,node1.example.com,...,node4.example.com" \
#   RPC_PORTS="8545,8545,...,8545" \
#   SSH_USER="miraset" \
#   SERVICE_NAME="miraset-chain" \
#   scripts/testnet/fault_suite.sh
#
# Environment overrides:
#   TESTNET_HOSTS   comma-separated SSH hostnames in node index order 0..4
#   RPC_PORTS       comma-separated RPC ports, default "8545" repeated 5 times
#   SSH_USER        SSH login name, default "miraset"
#   SSH_KEY         optional SSH private key path
#   SERVICE_NAME    systemd service name without .service, default "miraset-chain"
#   PROGRESS_WINDOW seconds to wait for progress, default 60
#   MAX_LAG         max allowed blocks behind, default 5
#   SUDO            command for passwordless sudo on remote host, default "sudo"
#
# The script uses only SSH and standard Linux tools on the targets (systemctl,
# iptables or nftables, rm). No Docker is required.
set -euo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$HERE/../.." && pwd)"
CHECK="python3 $ROOT/scripts/devnet/check_consensus.py"

# ---------------------------------------------------------------------------
# Configuration
# ---------------------------------------------------------------------------
HOSTS_CSV="${TESTNET_HOSTS:-}"
if [[ -z "$HOSTS_CSV" ]]; then
  echo "error: set TESTNET_HOSTS to a comma-separated list of 5 hostnames" >&2
  exit 2
fi
IFS=',' read -r -a HOSTS <<< "$HOSTS_CSV"
if [[ "${#HOSTS[@]}" -ne 5 ]]; then
  echo "error: TESTNET_HOSTS must contain exactly 5 hosts, got ${#HOSTS[@]}" >&2
  exit 2
fi

RPCS_CSV="${RPC_PORTS:-}"
if [[ -z "$RPCS_CSV" ]]; then
  RPCS_CSV="8545,8545,8545,8545,8545"
fi
IFS=',' read -r -a RPCS <<< "$RPCS_CSV"

USER="${SSH_USER:-miraset}"
SVC="${SERVICE_NAME:-miraset-chain}"
SUDO="${SUDO:-sudo}"
WINDOW="${PROGRESS_WINDOW:-60}"
LAG="${MAX_LAG:-5}"
SSH_OPTS=(-o BatchMode=yes -o StrictHostKeyChecking=accept-new -o ConnectTimeout=5)
[[ -n "${SSH_KEY:-}" ]] && SSH_OPTS+=("-i" "$SSH_KEY")

ALL_RPCS=""
for i in 0 1 2 3 4; do
  port="${RPCS[$i]:-8545}"
  rpc="http://${HOSTS[$i]}:${port}"
  ALL_RPCS+="${ALL_RPCS:+,}$rpc"
done

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------
step() { printf '\n=== %s ===\n' "$*"; }

ssh_to() { # $1 = index, rest = remote command
  local host="${HOSTS[$1]}"
  shift
  ssh "${SSH_OPTS[@]}" "${USER}@${host}" "$@"
}

rpc_url() { # $1 = index
  echo "http://${HOSTS[$1]}:${RPCS[$1]:-8545}"
}

rpcs_without() { # $1 = faulted node index
  local out=() i
  for i in 0 1 2 3 4; do
    [[ "$i" == "$1" ]] || out+=("http://${HOSTS[$i]}:${RPCS[$i]:-8545}")
  done
  (IFS=,; echo "${out[*]}")
}

expect_quorum_progress() { # $1 = faulted node index
  $CHECK --rpc "$(rpcs_without "$1")" --min-reachable 4 \
    --progress-window "$WINDOW" --min-progress 2
}

expect_full_recovery() {
  $CHECK --rpc "$ALL_RPCS" --min-reachable 5 --progress-window "$WINDOW" \
    --min-progress 2 --max-lag "$LAG"
}

# Use iptables if available, else nftables; best-effort.
partition_block() { # $1 = index
  local host="${HOSTS[$1]}"
  # Drop all outbound TCP from this host to the other validators' P2P ports.
  # We do not know which local port the kernel picks, so we filter by dest IP/port.
  # This is a simple hard partition; for a soft partition (loss), use tc instead.
  step "partition: blocking node$1 from all other validator P2P addresses"
  for j in 0 1 2 3 4; do
    [[ "$j" == "$1" ]] && continue
    # Try iptables first.
    ssh_to "$1" "$SUDO iptables -C OUTPUT -p tcp -d '${HOSTS[$j]}' -j DROP 2>/dev/null || \
      $SUDO iptables -I OUTPUT 1 -p tcp -d '${HOSTS[$j]}' -j DROP" || {
      # Fallback to nftables if iptables is not available.
      ssh_to "$1" "$SUDO nft list table inet filter >/dev/null 2>&1 || \
        $SUDO nft add table inet filter ; \
       $SUDO nft list chain inet filter output >/dev/null 2>&1 || \
        $SUDO nft add chain inet filter output { type filter hook output priority 0 \; policy accept \; } ; \
       $SUDO nft add rule inet filter output ip daddr ${HOSTS[$j]} drop" || true
    }
  done
}

partition_unblock() { # $1 = index
  step "heal: removing partition rules on node$1"
  for j in 0 1 2 3 4; do
    [[ "$j" == "$1" ]] && continue
    ssh_to "$1" "$SUDO iptables -D OUTPUT -p tcp -d '${HOSTS[$j]}' -j DROP 2>/dev/null || true" || true
    ssh_to "$1" "$SUDO nft flush chain inet filter output 2>/dev/null || true" || true
  done
}

# ---------------------------------------------------------------------------
# Pre-flight checks
# ---------------------------------------------------------------------------
step "preflight: SSH connectivity and service status"
for i in 0 1 2 3 4; do
  ssh_to "$i" "systemctl is-active '$SVC.service'" >/dev/null || {
    echo "FAULT SUITE FAILED: node$i ($USER@${HOSTS[$i]}) service $SVC not active"
    exit 1
  }
done

# Key isolation: each validator host must have exactly one key file in its key dir.
step "key isolation: each validator host sees only its own key file"
for i in 0 1 2 3 4; do
  found="$(ssh_to "$i" 'ls -1 /var/lib/miraset-key/*.key 2>/dev/null || true')"
  count="$(echo "$found" | grep -c '.key$' || true)"
  if [[ "$count" -ne 1 ]]; then
    echo "FAULT SUITE FAILED: node$i sees $count key file(s):"
    echo "$found"
    exit 1
  fi
done

# Baseline
step "baseline: all 5 validators commit and agree"
"$ROOT/scripts/devnet/transfer.sh" bob 1000 >/dev/null || true
expect_full_recovery

# ---------------------------------------------------------------------------
# Scenarios
# ---------------------------------------------------------------------------
step "crash: stop node4 via systemctl"
ssh_to 4 "$SUDO systemctl stop '$SVC.service'"
"$ROOT/scripts/devnet/transfer.sh" bob 1000 >/dev/null || true
expect_quorum_progress 4
step "recover: start node4"
ssh_to 4 "$SUDO systemctl start '$SVC.service'"
expect_full_recovery

step "hang: pause node3 process (SIGSTOP)"
ssh_to 3 "$SUDO killall -STOP '$SVC'"
expect_quorum_progress 3
step "recover: continue node3"
ssh_to 3 "$SUDO killall -CONT '$SVC'"
expect_full_recovery

step "partition: isolate node2 from other validators"
partition_block 2
expect_quorum_progress 2
step "heal: reconnect node2"
partition_unblock 2
expect_full_recovery

step "sigkill: kill -9 node1"
ssh_to 1 "$SUDO systemctl kill -s SIGKILL --kill-who=main '$SVC.service' || $SUDO killall -9 '$SVC'"
expect_quorum_progress 1
step "recover: restart node1; its signing guard keeps previously signed votes"
ssh_to 1 "$SUDO systemctl start '$SVC.service'"
expect_full_recovery

# Vote signing guard resync: chain data is disposable, the guard is not.
step "resync: delete node1 chain data, keep its signing guard"
ssh_to 1 "$SUDO systemctl stop '$SVC.service'"
ssh_to 1 "$SUDO rm -rf /var/lib/miraset/*"
ssh_to 1 "$SUDO systemctl start '$SVC.service'"
expect_quorum_progress 1
step "recover: node1 resyncs from genesis and catches up"
expect_full_recovery

# ---------------------------------------------------------------------------
# Final assertions
# ---------------------------------------------------------------------------
step "no safety halts in any validator journal"
for i in 0 1 2 3 4; do
  if ssh_to "$i" "journalctl -u '$SVC.service' --since '1 hour ago' -q | grep -q 'SAFETY HALT'" 2>/dev/null; then
    echo "FAULT SUITE FAILED: node$i reported SAFETY HALT"
    ssh_to "$i" "journalctl -u '$SVC.service' --since '1 hour ago' | grep 'SAFETY HALT'" || true
    exit 1
  fi
done

step "final: every height agrees on all 5 validators"
$CHECK --rpc "$ALL_RPCS" --min-reachable 5 --max-lag "$LAG"

echo "TESTNET FAULT SUITE PASSED"
