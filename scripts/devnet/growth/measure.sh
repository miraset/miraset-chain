#!/usr/bin/env bash
# Single-validator chain growth: three load phases, offline compacted snapshot after each. Epochs are
# short and are closed all the time, so the snapshots hold what a settled task leaves for good.
set -uo pipefail
# Usage: MIRASET_BIN=target/release/miraset-chain CLOSE_BIN=target/release/examples/close_epoch \
#   OUT=<new dir> measure.sh (PHASE_SECS, PHASES, EPOCH_SECS, CASE_LIST="name:hours:rate:share ..." optional).
B=$(realpath "${MIRASET_BIN:?set MIRASET_BIN to a release build}"); export MIRASET_BIN=$B
CLOSE_BIN=$(realpath "${CLOSE_BIN:?build it with cargo build --release --example close_epoch}"); export CLOSE_BIN
CLOSER=$(realpath "$(dirname "$0")/close_epochs.sh"); EPOCH_SECS=${EPOCH_SECS:-300}; CHALLENGE_SECS=5
PHASE_SECS=${PHASE_SECS:-2700}; PHASES=${PHASES:-3}; OUT=${OUT:?set OUT to a new directory}
mkdir -p "$OUT"; CSV=$OUT/sizes.csv; SAMPLES=$OUT/samples.csv
echo "phase,name,height,blocks_phase,txs_phase,receipts_phase,payload_bytes_phase,file_bytes,compact_bytes" > "$CSV"
echo "epoch,phase,name,height,file_bytes,rss_bytes,cpu_seconds" > "$SAMPLES"
# name retention_hours rate receipt_share
CASES=("idle-r1 1 0 0" "idle-arch 0 0 0" "tx-r1 1 10 0" "tx-arch 0 10 0" "rc-r1 1 5 1" "rc-arch 0 5 1" "mix-r1 1 20 0.5")
[ -n "${CASE_LIST:-}" ] && { CASES=(); for c in $CASE_LIST; do CASES+=("${c//:/ }"); done; }
m(){ curl -s -m 5 "127.0.0.1:$1/metrics" | awk -v k="$2" '$1==k{print $2}'; }
declare -a PID LG CL
stop_all(){ for p in "${CL[@]:-}" "${LG[@]:-}" "${PID[@]:-}"; do [ -n "$p" ] && kill "$p" 2>/dev/null; done; }
trap 'stop_all; exit 1' INT TERM
i=0; for c in "${CASES[@]}"; do set -- $c
  "$B" devnet-init --out "$OUT/$1" --validators 1 --p2p-addr-template "127.0.0.{i}:$((19900+i))" --faucet-balance 1000000000000000000 >/dev/null
  gov=$("$B" address --key-file "$OUT/$1/governance.key" | python3 -c 'import json,sys;print(json.load(sys.stdin)["address"])')
  python3 - "$OUT/$1/genesis.json" "$gov" "$EPOCH_SECS" "$CHALLENGE_SECS" <<'P'
import json,sys
path,gov,epoch,challenge=sys.argv[1],sys.argv[2],int(sys.argv[3]),int(sys.argv[4]); g=json.load(open(path))
g["accounts"].append({"address":gov,"balance":10**9})
g["protocol"].update(epoch_seconds=epoch,submit_window_seconds=epoch-2*challenge,challenge_window_seconds=challenge)
json.dump(g,open(path,"w"),indent=2)
P
  i=$((i+1)); done
for ph in $(seq "$PHASES"); do
  i=0; for c in "${CASES[@]}"; do set -- $c; D=$OUT/$1
    "$B" start --genesis "$D/genesis.json" --key-file "$D/node0.key" --data-dir "$D/data" --rpc-addr 127.0.0.1:$((18500+i)) --p2p-addr 127.0.0.1:$((19900+i)) \
      --min-block-interval-ms 1000 --rpc-submit-rate 1000 --rpc-submit-burst 1000 --witness-retention-hours "$2" >> "$D/node.log" 2>&1 & PID[$i]=$!; i=$((i+1)); done
  sleep 10
  i=0; for c in "${CASES[@]}"; do set -- $c; D=$OUT/$1; LG[$i]=
    "$CLOSER" "127.0.0.1:$((18500+i))" "$D" >> "$D/closes.log" 2>&1 & CL[$i]=$!
    if [ "$3" != 0 ]; then "$B" loadgen --rpc http://127.0.0.1:$((18500+i)) --faucet-key "$D/faucet.key" --coordinator-key "$D/coordinator.key" \
      --senders 32 --rate "$3" --receipt-share "$4" --duration-secs $((PHASE_SECS-120)) > "$D/loadgen-$ph.json" 2> "$D/loadgen-$ph.err" & LG[$i]=$!; fi; i=$((i+1)); done
  end=$((SECONDS+PHASE_SECS))
  while [ $SECONDS -lt $end ]; do
    i=0; for c in "${CASES[@]}"; do set -- $c; p=$((18500+i))
      echo "$(date +%s),$ph,$1,$(m $p miraset_committed_height),$(m $p 'miraset_storage_bytes{file="chain_db"}'),$(m $p miraset_process_resident_bytes),$(m $p miraset_process_cpu_seconds_total)" >> "$SAMPLES"; i=$((i+1)); done
    left=$((end-SECONDS)); sleep $(( left<60 ? (left>0?left:0) : 60 )); done
  for p in "${LG[@]}"; do [ -n "$p" ] && { wait "$p" || echo "loadgen $p failed in phase $ph" >&2; }; done
  i=0; for c in "${CASES[@]}"; do set -- $c; p=$((18500+i)); D=$OUT/$1
    stats="$(m $p miraset_block_txs_count),$(m $p miraset_block_txs_sum),$(m $p miraset_block_receipts_sum),$(m $p miraset_block_payload_bytes_sum)"
    kill "${CL[$i]}"; wait "${CL[$i]}" 2>/dev/null
    kill "${PID[$i]}"; wait "${PID[$i]}" || echo "$1 exited non-zero in phase $ph" >&2
    h=$("$B" db inspect --data-dir "$D/data" | grep -oP '"committed_height": \K\d+')
    c=$("$B" db compact --data-dir "$D/data"); 
    echo "$ph,$1,$h,$stats,$(grep -oP '"bytes_before": \K\d+' <<<"$c"),$(grep -oP '"bytes_after": \K\d+' <<<"$c")" >> "$CSV"; i=$((i+1)); done
done
i=0; for c in "${CASES[@]}"; do set -- $c; "$B" db verify --data-dir "$OUT/$1/data" --genesis "$OUT/$1/genesis.json" > "$OUT/$1/verify.json" && echo "$1 verify ok" || echo "$1 verify FAILED"; done
echo done
