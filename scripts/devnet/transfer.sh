#!/usr/bin/env bash
# Submit a signed faucet transfer to a devnet node and print the RPC response.
# Usage: scripts/devnet/transfer.sh <to> <amount> [rpc_url]
# <amount> is in base units: 1 MIR = 1000000.
# The faucet key lives only in the `faucet-key` volume, mounted by the one-shot `faucet` tool
# container (no network); validator containers never see it.
set -euo pipefail

TO="${1:?recipient address required}"
AMOUNT="${2:?amount required}"
RPC="${3:-http://127.0.0.1:8545}"
COMPOSE="${COMPOSE:-docker compose}"
FAUCET_KEY=/keys/faucet/faucet.key
faucet_tool() { $COMPOSE run --rm -T faucet "$@"; }

# The faucet's account address: the hash of its hybrid public key (`address` prints JSON).
faucet=$(faucet_tool address --key-file "$FAUCET_KEY" \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["address"])')
account=$(curl -fsS "$RPC/v1/accounts/$faucet")
nonce=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["data"]["nonce"])' <<<"$account")
# Transfers are signed for one network (TX:SIGN:v4). The faucet tool computes its id from the
# genesis file, not from what the RPC node reports. At nonce 0 the transfer carries the faucet's
# public key, which registers it; later ones refer to the registered key.
tx=$(faucet_tool sign-transfer --key-file "$FAUCET_KEY" --to "$TO" --amount "$AMOUNT" --nonce "$nonce" --genesis /devnet/genesis.json)
curl -fsS -X POST -H 'content-type: application/json' --data "$tx" "$RPC/v1/transactions"
echo
