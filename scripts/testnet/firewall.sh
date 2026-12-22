#!/usr/bin/env bash
# Minimal host firewall for a MIRASET testnet validator (IPv4 and IPv6).
# Run as root on every validator host; running it again replaces the previous rules.
#
#   sudo VALIDATOR_PEERS="203.0.113.11 203.0.113.12 ..." RPC_NETS="10.0.0.0/8" firewall.sh
#
# It filters only the P2P and RPC ports in the INPUT chain. Not covered: SSH and every other
# port (your base policy), ports published by Docker (`-p` bypasses INPUT; use `--network host`),
# and persistence across reboots (netfilter-persistent or a boot unit).
set -euo pipefail

# Validator addresses that may send P2P traffic to this host. Space-separated.
VALIDATOR_PEERS="${VALIDATOR_PEERS:-}"
# Interface to bind the rules to. Empty = all interfaces.
IFACE="${IFACE:-}"
# P2P and RPC ports.
P2P_PORT="${P2P_PORT:-9948}"
RPC_PORT="${RPC_PORT:-8545}"
# Networks that may use RPC besides this host itself. Space-separated; empty = localhost only.
RPC_NETS="${RPC_NETS:-}"

if [[ -z "$VALIDATOR_PEERS" ]]; then
  echo "error: set VALIDATOR_PEERS to the other validators' addresses (P2P would be closed)" >&2
  exit 2
fi

# Optional: enable BBR and disable slow-start-after-idle if not already set.
sysctl -w net.ipv4.tcp_slow_start_after_idle=0 2>/dev/null || true
modprobe tcp_bbr 2>/dev/null || true
sysctl -w net.ipv4.tcp_congestion_control=bbr 2>/dev/null || true

# IPv6 sources contain a colon; everything else belongs to iptables.
of_family() { # $1 = 4|6, rest = addresses
  local family="$1" address
  shift
  for address in "$@"; do
    if [[ "$address" == *:* ]]; then
      [[ "$family" == 6 ]] && echo "$address"
    elif [[ "$family" == 4 ]]; then
      echo "$address"
    fi
  done
  return 0
}

# One chain: this host, replies, the allowed sources, nothing else.
chain_rules() { # $1 = chain, rest = allowed sources
  local chain="$1" source
  shift
  echo "-A $chain -i lo -j ACCEPT"
  echo "-A $chain -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT"
  for source in "$@"; do
    echo "-A $chain -s $source -j ACCEPT"
  done
  echo "-A $chain -j DROP"
}

jump() { # $1 = iptables command, $2 = port, $3 = chain
  local rule=(-p tcp --dport "$2" -j "$3")
  [[ -n "$IFACE" ]] && rule=(-i "$IFACE" "${rule[@]}")
  "$1" -C INPUT "${rule[@]}" 2>/dev/null || "$1" -I INPUT 1 "${rule[@]}"
}

apply() { # $1 = 4|6, $2 = iptables command
  local peers nets
  # shellcheck disable=SC2086 # word splitting separates the addresses
  mapfile -t peers < <(of_family "$1" $VALIDATOR_PEERS)
  # shellcheck disable=SC2086
  mapfile -t nets < <(of_family "$1" $RPC_NETS)
  # --noflush replaces only the chains named here, in one atomic step, so a second run leaves
  # neither duplicates nor a moment without rules.
  {
    echo "*filter"
    echo ":MIRASET_P2P - [0:0]"
    echo ":MIRASET_RPC - [0:0]"
    chain_rules MIRASET_P2P "${peers[@]}"
    chain_rules MIRASET_RPC "${nets[@]}"
    echo "COMMIT"
  } | "$2-restore" --noflush
  jump "$2" "$P2P_PORT" MIRASET_P2P
  jump "$2" "$RPC_PORT" MIRASET_RPC
}

apply 4 "${IPT:-iptables}"
if [[ -e /proc/net/if_inet6 ]]; then
  apply 6 "${IP6T:-ip6tables}"
fi

echo "MIRASET firewall applied. P2P port $P2P_PORT open to: $VALIDATOR_PEERS"
echo "RPC port $RPC_PORT open to: localhost ${RPC_NETS}"
