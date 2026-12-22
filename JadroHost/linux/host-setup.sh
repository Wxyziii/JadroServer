#!/usr/bin/env bash
# Makes this Linux, which Jadro Host set up for itself on a friend's PC, a machine that runs maps:
# joins the tailnet as a guest, then rootless Docker and the Jadro Agent, and lets players reach
# the maps at this home's public address over Tailscale only. Run again any time; it goes on
# where it stopped. Lines that start with "== " are what the app shows.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
invite=/root/jadro-invite.json
[[ $EUID == 0 ]] || { echo "Run this as root."; exit 1; }
export DEBIAN_FRONTEND=noninteractive
field() { python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get(sys.argv[2], ""))' "$invite" "$1"; }

echo "== Preparing Linux"
for _ in $(seq 1 60); do systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded' && break; sleep 1; done
apt-get update -qq >/dev/null
apt-get install -y -qq curl ca-certificates iptables iputils-ping python3 >/dev/null
[[ -s $invite ]] || { echo "The invite is missing. Paste it again in Jadro Host."; exit 1; }
server=$(field server); name=$(field name); games=$(field games_mb)

echo "== Joining the private network"
if [[ -n ${JADRO_TEST_ADDRESS:-} ]]; then
    address=$JADRO_TEST_ADDRESS
else
    if ! command -v tailscale >/dev/null; then
        . /etc/os-release
        curl -fsSL "https://pkgs.tailscale.com/stable/ubuntu/$VERSION_CODENAME.noarmor.gpg" -o /usr/share/keyrings/tailscale-archive-keyring.gpg
        curl -fsSL "https://pkgs.tailscale.com/stable/ubuntu/$VERSION_CODENAME.tailscale-keyring.list" -o /etc/apt/sources.list.d/tailscale.list
        apt-get update -qq >/dev/null
        apt-get install -y -qq tailscale >/dev/null
    fi
    systemctl enable --now tailscaled >/dev/null 2>&1
    if ! tailscale ip -4 >/dev/null 2>&1; then
        key=$(mktemp); chmod 600 "$key"; field tailscale > "$key"
        host=$(printf 'jadro-%s' "$name" | tr '[:upper:] _' '[:lower:]--' | tr -cd 'a-z0-9-' | cut -c1-60)
        # Takes no routes of the tailnet: this PC only offers maps.
        tailscale up --auth-key="file:$key" --hostname="$host" --accept-routes=false --timeout=60s ||
            { rm -f "$key"; echo "Tailscale didn't accept the invite. Ask for a new one."; exit 1; }
        rm -f "$key"
    fi
    address=$(tailscale ip -4 | head -1)
fi
echo "This PC is $address in the private network"

# A new invite counts even when this PC was in Jadro before and has been removed there.
rm -f /etc/jadro/agent/enrolled
python3 -I -c 'import json,sys; open(sys.argv[2],"w").write(json.load(open(sys.argv[1]))["ca"])' "$invite" "$here/ca.pem"
JADRO_SERVER=$server JADRO_MACHINE_NAME=$name JADRO_GAMES_MB=$games JADRO_NETWORKS="tailnet=$address" \
    JADRO_DNS=1.1.1.1 JADRO_ENROLL_TOKEN=$(field enroll) bash "$here/setup-wsl.sh"

echo "== Opening the maps to players"
# In the server's own home the server announces the public address already. A second machine that
# did so too could take the players of every other map.
near=false
if [[ -z ${JADRO_TEST_ADDRESS:-} ]]; then
    public=$(curl -4 -sSf --max-time 20 https://ifconfig.me || true)
    tailscale ping --timeout=3s "$server" >/dev/null 2>&1 || true
    if tailscale status --json | python3 -I "$here/host-home.py" "$server" "${public:-none}"; then near=true; fi
fi
if [[ $near == true ]]; then
    systemctl disable --now jadro-ark-network.service jadro-ark-network-check.timer >/dev/null 2>&1 || true
    tailscale set --advertise-routes=
    echo "This PC is in the same home as the server: join its maps at $address"
elif [[ -z ${JADRO_TEST_ADDRESS:-} ]]; then
    install -m 0755 "$here/jadro-ark-network.sh" /usr/local/sbin/jadro-ark-network
    install -m 0644 "$here/jadro-ark-network.service" "$here/jadro-ark-network-check.service" "$here/jadro-ark-network-check.timer" /etc/systemd/system/
    wan=$(ip -4 route show default | awk '{print $5; exit}')
    printf 'FORWARDS="7777-9999=%s"\nWAN=%s\n' "$address" "$wan" > /etc/jadro/ark-network.env
    systemctl daemon-reload
    systemctl enable jadro-ark-network.service >/dev/null 2>&1
    systemctl restart jadro-ark-network.service
    systemctl enable --now jadro-ark-network-check.timer >/dev/null 2>&1
fi
# Used up, and nobody else's business.
rm -f "$invite"
echo "== Ready"
