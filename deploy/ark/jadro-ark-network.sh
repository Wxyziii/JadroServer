#!/usr/bin/env bash
# Lets players on Tailscale reach ARK maps at the home's public address, which Steam lists, without
# opening anything on the router. Tailscale carries that one address to this machine; here each
# block of map ports goes to the machine that runs those maps. Only traffic that arrives through
# Tailscale is touched. Settings in /etc/jadro/ark-network.env:
#   FORWARDS="7777-7840=192.168.1.10 7841-7904=192.168.1.20"   port block = machine's home address
#   WAN=wlp3s0                                                  the interface toward the home network
# Run by jadro-ark-network.service at boot; "stop" removes the rules.
set -euo pipefail
. /etc/jadro/ark-network.env
chain=JADRO-ARK
self=$(ip -4 -o addr show dev "$WAN" | awk '{print $4}' | cut -d/ -f1 | head -1)

clear() {
    for table in nat filter; do
        iptables -t $table -S | grep -q -- "-N $chain" || continue
        case $table in
            nat) iptables -t nat -D PREROUTING -i tailscale0 -j $chain 2>/dev/null || true
                 iptables -t nat -D POSTROUTING -j $chain-OUT 2>/dev/null || true
                 iptables -t nat -F $chain-OUT 2>/dev/null; iptables -t nat -X $chain-OUT 2>/dev/null || true ;;
            filter) iptables -D FORWARD -j $chain 2>/dev/null || true ;;
        esac
        iptables -t $table -F $chain; iptables -t $table -X $chain
    done
}
seen=/run/jadro-ark-network.public
public=""
if [[ ${1:-start} != stop ]]; then
    public=$(curl -4 -sSf --max-time 20 https://ifconfig.me)
fi
# From a timer: homes get a new public address now and then. Nothing to do while it is the same.
if [[ ${1:-start} == check ]]; then
    [[ $public != "$(cat "$seen" 2>/dev/null)" ]] || exit 0
    exec systemctl restart jadro-ark-network.service
fi
clear
[[ ${1:-start} == stop ]] && exit 0

[[ $public =~ ^[0-9]+(\.[0-9]+){3}$ ]] || { echo "Couldn't find the public address"; exit 1; }
sysctl -qw net.ipv4.ip_forward=1
routes=$(tailscale debug prefs | python3 -c 'import json,sys; print(",".join(json.load(sys.stdin).get("AdvertiseRoutes") or []))')
if [[ $routes != "$public/32" ]]; then
    tailscale set --advertise-routes="$public/32"
    echo "The public address is now $public: approve $public/32 for this machine in the Tailscale admin console."
fi
iptables -t nat -N $chain; iptables -t nat -N $chain-OUT; iptables -N $chain
iptables -t nat -A PREROUTING -i tailscale0 -j $chain
iptables -t nat -A POSTROUTING -j $chain-OUT
iptables -A FORWARD -j $chain
for forward in $FORWARDS; do
    ports=${forward%%=*}; target=${forward#*=}
    iptables -t nat -A $chain -d "$public" -p udp --dport "${ports/-/:}" -j DNAT --to-destination "$target"
    if [[ $target != "$self" ]] && ! ip -4 -o addr show | grep -qF " $target/"; then
        # Another machine: it answers this one, which sends the answer back through Tailscale.
        iptables -A $chain -i tailscale0 -o "$WAN" -d "$target" -p udp --dport "${ports/-/:}" -j ACCEPT
        iptables -A $chain -i "$WAN" -o tailscale0 -s "$target" -p udp --sport "${ports/-/:}" -j ACCEPT
        iptables -t nat -A $chain-OUT -o "$WAN" -d "$target" -p udp --dport "${ports/-/:}" -j MASQUERADE
    fi
    echo "Ports $ports at $public go to $target"
done
printf '%s' "$public" > "$seen"
