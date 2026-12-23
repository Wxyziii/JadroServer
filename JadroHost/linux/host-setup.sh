#!/usr/bin/env bash
# Makes this Linux, which Jadro Host set up for itself on a friend's PC, a machine that runs maps.
#   host-setup.sh prepare   everything that needs no invite: packages, Tailscale, rootless Docker
#   host-setup.sh           joins the tailnet as a guest with the invite, then the Jadro Agent,
#                           and lets players reach the maps over Tailscale only
#   host-setup.sh repair    the same for a PC that has joined already, without an invite
# Run any of them again any time; they go on where they stopped and keep what is there. Lines that
# start with "== " are what the app shows.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
mode=${1:-setup}
invite=/root/jadro-invite.json
# What a repair needs to know; nothing in it is secret.
known=/etc/jadro/host.json
[[ $EUID == 0 ]] || { echo "Run this as root."; exit 1; }
export DEBIAN_FRONTEND=noninteractive
[[ $mode == repair ]] && from=$known || from=$invite
field() { python3 -I -c 'import json,sys; print(json.load(open(sys.argv[1])).get(sys.argv[2], ""))' "$from" "$1"; }

echo "== Preparing Linux"
for _ in $(seq 1 60); do systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded' && break; sleep 1; done
if [[ $(command -v curl iptables ping python3 update-ca-certificates 2>/dev/null | wc -l) != 5 ]]; then
    apt-get update -qq >/dev/null || { echo "Couldn't download Linux packages. Is this PC online?"; exit 1; }
    apt-get install -y -qq curl ca-certificates iptables iputils-ping python3 >/dev/null
fi
if [[ -z ${JADRO_TEST_ADDRESS:-} ]] && ! command -v tailscale >/dev/null; then
    . /etc/os-release
    curl -fsSL "https://pkgs.tailscale.com/stable/ubuntu/$VERSION_CODENAME.noarmor.gpg" -o /usr/share/keyrings/tailscale-archive-keyring.gpg
    curl -fsSL "https://pkgs.tailscale.com/stable/ubuntu/$VERSION_CODENAME.tailscale-keyring.list" -o /etc/apt/sources.list.d/tailscale.list
    apt-get update -qq >/dev/null
    apt-get install -y -qq tailscale >/dev/null
fi
if [[ $mode == prepare ]]; then
    JADRO_PREPARE=1 JADRO_DNS=1.1.1.1 bash "$here/setup-wsl.sh"
    echo "== Prepared"
    exit 0
fi
[[ -s $from ]] || { echo "The invite is missing. Paste it again in Jadro Host."; exit 1; }
server=$(field server); name=$(field name); games=$(field games_mb)

echo "== Joining the private network"
if [[ -n ${JADRO_TEST_ADDRESS:-} ]]; then
    address=$JADRO_TEST_ADDRESS
else
    systemctl enable --now tailscaled >/dev/null 2>&1
    for _ in $(seq 1 15); do tailscale ip -4 >/dev/null 2>&1 && break; sleep 1; [[ $mode == repair ]] || break; done
    if ! tailscale ip -4 >/dev/null 2>&1; then
        [[ $mode != repair ]] || { echo "This PC isn't in the private network any more. Ask for a new invite."; exit 1; }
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

if [[ $mode == repair ]]; then
    [[ -e /etc/jadro/agent/enrolled && -s /etc/jadro/agent/ca.pem ]] || { echo "This PC never finished connecting to Jadro. Ask for a new invite."; exit 1; }
    cp /etc/jadro/agent/ca.pem "$here/ca.pem"
    enroll=""
else
    # A new invite counts even when this PC was in Jadro before and has been removed there.
    rm -f /etc/jadro/agent/enrolled
    python3 -I -c 'import json,sys; open(sys.argv[2],"w").write(json.load(open(sys.argv[1]))["ca"])' "$invite" "$here/ca.pem"
    enroll=$(field enroll)
fi
JADRO_SERVER=$server JADRO_MACHINE_NAME=$name JADRO_GAMES_MB=$games JADRO_NETWORKS="tailnet=$address" \
    JADRO_DNS=1.1.1.1 JADRO_ENROLL_TOKEN=$enroll bash "$here/setup-wsl.sh"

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
if [[ $mode != repair ]]; then
    python3 -I -c 'import json,sys; d=json.load(open(sys.argv[1])); json.dump({k: d.get(k) for k in ("server","name","games_mb")}, open(sys.argv[2],"w"))' "$invite" "$known"
    # Used up, and nobody else's business.
    rm -f "$invite"
fi
echo "== Ready"
