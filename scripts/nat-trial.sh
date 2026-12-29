#!/usr/bin/env bash
# Two "homes" that can reach each other only over IPv6, each behind a router
# whose firewall blocks incoming connections; over IPv4 each router changes
# the port per destination. Pairs two sharere-cli copies by invite and sends
# a file, through the real relays. Needs root on a throwaway Linux machine.
#
#   scripts/nat-trial.sh path/to/sharere-cli [label] [open|blocked]
#
# "blocked": the network between the homes drops IPv6, so only a relay works.
set -euo pipefail
cli="$(realpath "$1")"; label="${2:-trial}"; mode="${3:-open}"
[ -n "${GITHUB_ACTIONS:-}" ] || { echo "Changes firewall rules: only for GitHub's machines."; exit 1; }
out=$(ip route show default | awk '{print $5; exit}')
sysctl -qw net.ipv4.ip_forward=1
for n in ha ra rb hb; do ip netns del $n 2>/dev/null || true; ip netns add $n; ip -n $n link set lo up; done
home() { # name router net4 net6 hostlink
  local h=$1 r=$2 n4=$3 n6=$4 up=$5
  ip link add l0 netns "$h" type veth peer name lan netns "$r"
  ip -n "$h" addr add 10.$n4.0.2/24 dev l0; ip -n "$h" -6 addr add 2001:db8:$n6::2/64 dev l0 nodad
  ip -n "$r" addr add 10.$n4.0.1/24 dev lan; ip -n "$r" -6 addr add 2001:db8:$n6::1/64 dev lan nodad
  ip -n "$h" link set l0 up; ip -n "$r" link set lan up
  ip -n "$h" route add default via 10.$n4.0.1; ip -n "$h" -6 route add default via 2001:db8:$n6::1
  ip link del "up$n4" 2>/dev/null || true
  ip link add "up$n4" type veth peer name wan netns "$r"
  ip addr add $up.1/24 dev "up$n4"; ip link set "up$n4" up
  ip -n "$r" addr add $up.2/24 dev wan; ip -n "$r" link set wan up; ip -n "$r" route add default via $up.1
  ip netns exec "$r" sysctl -qw net.ipv4.ip_forward=1 net.ipv6.conf.all.forwarding=1
  for t in iptables ip6tables; do
    ip netns exec "$r" $t -P FORWARD DROP
    ip netns exec "$r" $t -A FORWARD -i lan -j ACCEPT
    ip netns exec "$r" $t -A FORWARD -m conntrack --ctstate ESTABLISHED,RELATED -j ACCEPT
  done
  ip netns exec "$r" iptables -t nat -A POSTROUTING -o wan -j MASQUERADE --random-fully
  iptables -t nat -A POSTROUTING -s $up.0/24 -o "$out" -j MASQUERADE --random-fully
  iptables -I FORWARD -i "up$n4" -o "$out" -j ACCEPT; iptables -I FORWARD -i "$out" -o "up$n4" -j ACCEPT
  mkdir -p "/etc/netns/$h"; echo "nameserver 8.8.8.8" > "/etc/netns/$h/resolv.conf"
}
home ha ra 71 a 10.81.0; home hb rb 72 b 10.82.0
iptables -I FORWARD -i up71 -o up72 -j DROP; iptables -I FORWARD -i up72 -o up71 -j DROP
# The internet between the homes: IPv6, 40 ms round trip.
ip link add x netns ra type veth peer name x netns rb
for r in ra rb; do ip -n $r link set x up; ip netns exec $r tc qdisc add dev x root netem delay 20ms; done
ip -n ra -6 addr add 2001:db8:f::1/64 dev x nodad; ip -n rb -6 addr add 2001:db8:f::2/64 dev x nodad
ip -n ra -6 route add 2001:db8:b::/64 via 2001:db8:f::2; ip -n rb -6 route add 2001:db8:a::/64 via 2001:db8:f::1
[ "$mode" = open ] || ip netns exec ra ip6tables -I FORWARD -o x -j DROP
ip netns exec ha curl -s4 -m 10 -o /dev/null https://dns.iroh.link || echo "warning: no internet in home A"
python3 "$(dirname "$0")/nat-trial.py" "$cli" "$label"
