#!/usr/bin/env bash
# The measurement plan's extra fault scenarios (TODO 8.5.3, §4.3), run under load by
# `SUITE=fault_extra.sh scripts/devnet/fault_load.sh …` (which sets COMPOSE to the stress devnet):
# - leader kill: SIGKILL a validator while it leads the current view, then restart it;
# - two sequential crashes: stop a second validator right after the first restarts, before it
#   has caught up (at most f = 1 down at a time, but only 3 of 5 may be voting);
# - disk full: node4's chain data on a small tmpfs that is then filled (expect a safety halt with
#   exit code 3 and a restart; recovery moves node4 back to its data volume);
# - clock skew of +30 s and +90 s on node4 (libfaketime; the P2P attestation tolerance is 60 s,
#   so +90 s should be refused as `bad_attestation`);
# - remote signer: node4 signs through a separate signer container, which is restarted.
# Step names follow fault_suite.sh ("recover: …nodeN…") so fault_summary.py reports catch-up.
# Usage (repo root, devnet up): [STEPS="skew signer"] COMPOSE="docker compose -p … -f docker-compose.yml -f …" \
#   scripts/devnet/fault_extra.sh
set -euo pipefail

COMPOSE="${COMPOSE:-docker compose}"
HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CHECK="python3 $HERE/check_consensus.py"
ALL_RPCS="http://127.0.0.1:8545,http://127.0.0.1:8546,http://127.0.0.1:8547,http://127.0.0.1:8548,http://127.0.0.1:8549"
PROGRESS_WINDOW="${PROGRESS_WINDOW:-45}"
DISK_MB="${DISK_MB:-1024}"
# STEPS: which scenarios to run, any of: disk leader sequential skew signer (default all).
STEPS="${STEPS:-disk leader sequential skew signer}"
HALT_WAIT_SECS=180
LEADER_WAIT_SECS=60

wants() { [[ " $STEPS " == *" $1 "* ]]; }

step() { printf '\n=== %s ===\n' "$*"; }

rpcs_without() { # $1 = index of the faulted node
  local out=() i
  for i in 0 1 2 3 4; do
    [[ "$i" == "$1" ]] || out+=("http://127.0.0.1:$((8545 + i))")
  done
  (IFS=,; echo "${out[*]}")
}

expect_quorum_progress() { # $1 = faulted node index
  $CHECK --rpc "$(rpcs_without "$1")" --min-reachable 4 \
    --progress-window "$PROGRESS_WINDOW" --min-progress 2
}

expect_full_recovery() {
  $CHECK --rpc "$ALL_RPCS" --min-reachable 5 --progress-window "$PROGRESS_WINDOW" --min-progress 2 \
    --max-lag "${MAX_LAG:-5}"
}

node4_with() { # recreate node4 from the devnet files plus the given override files
  local files=() f
  for f in "$@"; do files+=(-f "$HERE/faults/$f"); done
  $COMPOSE "${files[@]}" up -d --no-deps node4
}

volume_of() { # $1 = service, $2 = mount path -> docker volume name
  docker inspect "$($COMPOSE -f "$HERE/faults/node4-signer.yml" ps -aq "$1")" \
    --format "{{range .Mounts}}{{if eq .Destination \"$2\"}}{{.Name}}{{end}}{{end}}"
}

restarts() { docker inspect "$($COMPOSE ps -aq "$1")" --format '{{.RestartCount}}'; }

rejections() { # P2P handshake rejections by reason, summed over node0..node3
  local p
  for p in 8545 8546 8547 8548; do
    curl -fsS --max-time 2 "http://127.0.0.1:$p/metrics" 2>/dev/null | grep '^miraset_p2p_rejected_total' || true
  done | awk '{split($1, a, "reason=\""); split(a[2], r, "\""); s[r[1]] += $2} END {for (k in s) printf "%s=%d ", k, s[k]; print ""}'
}

leader_index() { # $1 = view -> index of the node that leads it (ascending identities, equal power;
  # a hybrid key is tag 0x02 ‖ Ed25519 identity ‖ ML-DSA key, so sorting the keys sorts identities)
  python3 -I -c '
import json, sys
genesis = json.loads(sys.argv[1])
ordered = sorted(genesis["validators"], key=lambda v: bytes.fromhex(v["pubkey"]))
print(ordered[int(sys.argv[2]) % len(ordered)]["p2p_addr"].split(":")[0].removeprefix("node"))
' "$GENESIS" "$1"
}

current_view() { # awk reads all input: an early `exit` would SIGPIPE curl and, with pipefail, fail
  curl -fsS --max-time 1 http://127.0.0.1:8545/metrics 2>/dev/null | awk '$1 == "miraset_view" {v = $2} END {print v}' || true
}

kill_when_leader() { # $1 = node index; SIGKILL it during a view it leads
  local deadline=$((SECONDS + LEADER_WAIT_SECS)) view
  while ((SECONDS < deadline)); do
    view="$(current_view)"
    if [[ -n "$view" && "$(leader_index "$view")" == "$1" ]]; then
      $COMPOSE kill -s SIGKILL "node$1" >/dev/null
      echo "killed node$1 in view $view (node0's current view)"
      return 0
    fi
    sleep 0.05
  done
  echo "FAULT SUITE FAILED: node$1 did not lead a view within ${LEADER_WAIT_SECS}s"
  return 1
}

wait_for_halt() { # $1 = restart count before the fault; wait for a restart of node4
  local before="$1" deadline=$((SECONDS + HALT_WAIT_SECS))
  while ((SECONDS < deadline)); do
    if (($(restarts node4) > before)); then
      echo "node4 restarted after $((SECONDS - deadline + HALT_WAIT_SECS))s, exit code $(docker inspect "$($COMPOSE ps -aq node4)" --format '{{.State.ExitCode}}')"
      $COMPOSE logs --no-color node4 2>/dev/null | grep 'SAFETY HALT' | tail -2 || echo "no SAFETY HALT line"
      return 0
    fi
    sleep 1
  done
  echo "node4 did not restart within ${HALT_WAIT_SECS}s"
  $COMPOSE logs --no-color --tail 20 node4 2>/dev/null || true
  return 1
}

if wants skew; then
  docker build -q -t miraset-chain:faketime -f "$HERE/faults/faketime.Dockerfile" "$HERE/faults" >/dev/null
fi
GENESIS="$($COMPOSE exec -T node0 cat /devnet/genesis.json)"

step "baseline: all 5 validators commit and agree"
expect_full_recovery

# Disk full first: node4 resyncs into the tmpfs from genesis, so the chain must still be small.
if wants disk; then
step "disk-full: node4 chain data on a ${DISK_MB} MiB tmpfs; resync from genesis"
node4_with node4-tmpfs.yml
expect_full_recovery
step "disk-full: fill node4's tmpfs, expect a safety halt (exit 3) and a restart"
before="$(restarts node4)"
$COMPOSE exec -T node4 sh -c 'free=$(df -m /var/lib/miraset | awk "NR==2 {print \$4}"); \
  dd if=/dev/zero of=/var/lib/miraset/filler bs=1M count=$((free - 4)) 2>&1 | tail -1; df -h /var/lib/miraset | tail -1'
wait_for_halt "$before"
step "recover: node4 back on its data volume (space freed)"
node4_with
expect_full_recovery
fi

if wants leader; then
step "leader kill: SIGKILL node1 while it leads the current view"
kill_when_leader 1
expect_quorum_progress 1
step "recover: start node1"
$COMPOSE start node1
expect_full_recovery
fi

if wants sequential; then
step "sequential crashes: stop node3, start it, and stop node2 before node3 catches up"
$COMPOSE stop node3
expect_quorum_progress 3
$COMPOSE start node3
$COMPOSE stop node2
expect_quorum_progress 2
step "recover: start node2 (node3 is catching up too)"
$COMPOSE start node2
expect_full_recovery
fi

if wants skew; then
for skew in +30s +90s; do
  step "skew: node4 wall clock ${skew}; P2P rejections before: $(rejections)"
  SKEW="$skew" node4_with node4-skew.yml
  sleep "$PROGRESS_WINDOW"
  expect_quorum_progress 4
  echo "P2P rejections after: $(rejections)"
  echo "node4 lag: $($CHECK --rpc "$ALL_RPCS" --min-reachable 5 --max-lag 1000000 2>&1 | tail -1)"
  $COMPOSE logs --no-color --since 60s node0 node1 node2 node3 2>/dev/null | grep -c 'too far' \
    | sed 's/^/peer log lines with "too far" in the last 60 s: /' || true
  step "recover: node4 clock restored (${skew} removed)"
  node4_with
  expect_full_recovery
done
fi

if wants signer; then
step "signer: node4 signs through a remote signer container"
$COMPOSE stop node4
SIGNER="$COMPOSE -f $HERE/faults/node4-signer.yml"
$SIGNER create node4-signer
docker run --rm --entrypoint cp \
  -v "$(volume_of node4 /var/lib/miraset-guard)":/var/lib/miraset:ro \
  -v "$(volume_of node4-signer /var/lib/miraset-guard)":/var/lib/miraset-guard \
  miraset-chain:devnet -p /var/lib/miraset/signing-guard.redb /var/lib/miraset-guard/signing-guard.redb
$SIGNER start node4-signer
node4_with node4-signer.yml
expect_full_recovery
step "signer restart: restart node4-signer under load"
before="$(restarts node4)"
$SIGNER restart node4-signer
expect_quorum_progress 4
sleep 10
echo "node4 restarts during the signer restart: $(( $(restarts node4) - before ))"
echo "node4 log lines about the signer or a halt (this container is replaced below):"
$COMPOSE logs --no-color --since 60s node4 2>/dev/null | grep -iE 'signer|SAFETY HALT|sign' | tail -8 || true
step "recover: node4 signs again through the restarted signer"
expect_full_recovery
step "signer: node4 back to its local key"
$COMPOSE stop node4
$SIGNER stop node4-signer
# The signer's guard records every vote it signed, a superset of what node4's network layer saw
# (a vote signed but never sent is only there), so it goes back over node4's guard.
signer_volumes="$(volume_of node4-signer /var/lib/miraset-guard) $(volume_of node4-signer /keys/node4)"
docker run --rm --entrypoint cp \
  -v "$(volume_of node4-signer /var/lib/miraset-guard)":/var/lib/miraset:ro \
  -v "$(volume_of node4 /var/lib/miraset-guard)":/var/lib/miraset-guard \
  miraset-chain:devnet -p /var/lib/miraset/signing-guard.redb /var/lib/miraset-guard/signing-guard.redb
$SIGNER rm -sf node4-signer
node4_with
docker volume rm $signer_volumes >/dev/null
expect_full_recovery

fi
step "no safety halts except the deliberate disk-full one"
halts="$($COMPOSE logs --no-color node0 node1 node2 node3 2>/dev/null | grep -c 'SAFETY HALT' || true)"
echo "SAFETY HALT lines on node0..node3: $halts"
[[ "$halts" == 0 ]] || { echo "FAULT SUITE FAILED: safety halt"; exit 1; }

step "final: every height agrees on all 5 validators"
$CHECK --rpc "$ALL_RPCS" --min-reachable 5 --max-lag "${MAX_LAG:-5}"
echo "FAULT SUITE PASSED"
