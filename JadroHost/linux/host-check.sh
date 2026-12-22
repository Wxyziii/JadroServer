#!/usr/bin/env bash
# Names every part of this Linux that is missing or broken, one a line; nothing when all is well.
# Changes nothing. "invite" means that only a new invite helps.
account=jadro-docker
has() { command -v "$1" >/dev/null 2>&1; }
part() { echo "$1"; }
cd /
for tool in curl iptables ping python3 setfacl; do has $tool || { part "Linux packages"; break; }; done
[[ -n ${JADRO_TEST_ADDRESS:-} ]] || has tailscale || part "Tailscale"
if ! has dockerd-rootless-setuptool.sh || ! uid=$(id -u $account 2>/dev/null); then
    part "map runner"
else
    # It starts with Linux, which may only just have woken up.
    good=false
    for _ in $(seq 1 25); do
        [[ -S /run/user/$uid/docker.sock ]] && timeout 5 sudo -u $account env "DOCKER_HOST=unix:///run/user/$uid/docker.sock" docker info >/dev/null 2>&1 && { good=true; break; }
        sleep 1
    done
    $good || part "map runner"
fi
[[ ${1:-} == prepared ]] && exit 0
[[ -x /opt/jadro/current/jadro-agent && -s /etc/jadro/agent.env && -s /etc/jadro/host.json && -e /etc/systemd/system/jadro-agent-access.service ]] &&
    systemctl is-enabled -q jadro-agent.service 2>/dev/null || part "Jadro Agent"
[[ -e /etc/jadro/agent/enrolled && -s /etc/jadro/agent/agent-token && -s /etc/jadro/agent/ca.pem ]] || part "invite"
if [[ -z ${JADRO_TEST_ADDRESS:-} ]] && has tailscale; then
    for _ in $(seq 1 15); do
        state=$(tailscale status --json 2>/dev/null | python3 -I -c 'import json,sys; print(json.load(sys.stdin).get("BackendState",""))' 2>/dev/null)
        [[ $state == Running || $state == NeedsLogin ]] && break
        sleep 1
    done
    [[ $state == NeedsLogin ]] && part "invite"
fi
exit 0
