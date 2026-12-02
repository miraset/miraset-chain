#!/usr/bin/env bash
# Minimal host firewall for a MIRASET testnet validator.
# Run once as root on every validator host. Adjust P2P_NET and RPC_NET for your topology.
# This script is intentionally simple; adapt it to nftables/your cloud provider as needed.
set -euo pipefail

# Validator addresses that may send P2P traffic to this host. Space-separated.
VALIDATOR_PEERS="${VALIDATOR_PEERS:-}"
# Interface to bind the rules to. Empty = all interfaces.
IFACE="${IFACE:-}"
# P2P and RPC ports.
P2P_PORT="${P2P_PORT:-9948}"
RPC_PORT="${RPC_PORT:-8545}"
# Networks allowed to access RPC. Bind RPC to localhost + reverse proxy if this is empty.
RPC_NETS="${RPC_NETS:-127.0.0.1/32}"

# Optional: enable BBR and disable slow-start-after-idle if not already set.
sysctl -w net.ipv4.tcp_slow_start_after_idle=0 2>/dev/null || true
modprobe tcp_bbr 2>/dev/null || true
sysctl -w net.ipv4.tcp_congestion_control=bbr 2>/dev/null || true

# Determine iptables command. Use iptables-legacy if nftables backend is missing.
IPT="${IPT:-iptables}"
$IPT -L -n >/dev/null 2>&1 || IPT=iptables-legacy

in_iface() { [[ -n "$IFACE" ]] && echo "-i $IFACE"; }

# Flush existing MIRASET chain if re-running.
$IPT -F MIRASET_P2P 2>/dev/null || true
$IPT -F MIRASET_RPC 2>/dev/null || true
$IPT -F MIRASET_IN 2>/dev/null || true
$IPT -X MIRASET_P2P 2>/dev/null || true
$IPT -X MIRASET_RPC 2>/dev/null || true
$IPT -X MIRASET_IN 2>/dev/null || true

$IPT -N MIRASET_P2P
$IPT -N MIRASET_RPC
$IPT -N MIRASET_IN

# Default: drop incoming on P2P/RPC ports unless explicitly allowed.
$IPT -I INPUT 1 $(in_iface) -p tcp --dport "$P2P_PORT" -j MIRASET_P2P
$IPT -I INPUT 1 $(in_iface) -p tcp --dport "$RPC_PORT" -j MIRASET_RPC

# P2P: accept only from other known validators.
for peer in $VALIDATOR_PEERS; do
  $IPT -A MIRASET_P2P -s "$peer" -p tcp --dport "$P2P_PORT" -j ACCEPT
done
$IPT -A MIRASET_P2P -j DROP

# RPC: accept only from allowed client/admin networks (default localhost).
for net in $RPC_NETS; do
  $IPT -A MIRASET_RPC -s "$net" -p tcp --dport "$RPC_PORT" -j ACCEPT
done
$IPT -A MIRASET_RPC -j DROP

# Allow loopback and established traffic (these are usually already present, but make explicit).
$IPT -I INPUT 1 -i lo -j ACCEPT
$IPT -I INPUT 1 -m state --state RELATED,ESTABLISHED -j ACCEPT

echo "MIRASET firewall applied. P2P port $P2P_PORT open to: $VALIDATOR_PEERS"
echo "RPC port $RPC_PORT open to: $RPC_NETS"
