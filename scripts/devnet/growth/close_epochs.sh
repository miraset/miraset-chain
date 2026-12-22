#!/usr/bin/env bash
# Close each epoch of a devnet node as soon as the node accepts it, until stopped.
# Usage: CLOSE_BIN=<close_epoch example> close_epochs.sh <rpc host:port> <devnet dir>
# The governance account must exist and hold enough for the fees (measure.sh funds it).
set -uo pipefail
RPC=$1; D=$2; FEE=1000
get(){ curl -s -m 5 "http://$RPC$1"; }
field(){ python3 -c 'import json,sys
v=json.load(sys.stdin)["data"]
for k in sys.argv[1].split("."): v=v[k]
print(v)' "$1" 2>/dev/null; }
GOV=$("${MIRASET_BIN:?}" address --key-file "$D/governance.key" | python3 -c 'import json,sys;print(json.load(sys.stdin)["address"])')
LEN=$(python3 -c 'import json,sys;print(json.load(open(sys.argv[1]))["protocol"]["epoch_seconds"])' "$D/genesis.json")
while sleep 2; do
  cur=$(get /v1/epochs/current); id=$(field epoch_id <<<"$cur"); start=$(field start_timestamp <<<"$cur")
  [ -n "$id" ] && [ -n "$start" ] && [ "$(date +%s)" -gt $((start+LEN)) ] || continue
  nonce=$(get "/v1/accounts/$GOV" | field nonce); [ -n "$nonce" ] || continue
  # Refused until the last challenge window is over: tried again in the next round.
  "${CLOSE_BIN:?}" "$D/genesis.json" "$D/governance.key" "$id" "$nonce" "$FEE" |
    curl -s -m 5 -o "$D/close.last" -w "$(date +%s) epoch $id nonce $nonce: %{http_code}\n" \
      -H 'content-type: application/json' --data-binary @- "http://$RPC/v1/transactions"
done
