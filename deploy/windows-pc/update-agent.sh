#!/usr/bin/env bash
# Replaces the Jadro Agent in WSL with the one in this folder. Maps keep running.
# In PowerShell, in this folder:  wsl.exe -d Ubuntu-24.04 -u root bash ./update-agent.sh
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
[[ $EUID == 0 ]] || { echo "Run this as root."; exit 1; }
[[ -s /etc/jadro/agent/agent-token ]] || { echo "Set the PC up with setup-pc.ps1 first."; exit 1; }
release=$(tr -dc 'a-zA-Z0-9._-' < "$here/release")
install -d -m 0755 "/opt/jadro/releases/$release"
install -m 0755 "$here/jadro-agent" "/opt/jadro/releases/$release/jadro-agent"
ln -sfn "/opt/jadro/releases/$release" /opt/jadro/current
since=$(date '+%Y-%m-%d %H:%M:%S')
systemctl restart jadro-agent.service
for _ in $(seq 1 40); do
    log=$(journalctl -u jadro-agent --since "$since" --no-pager -o cat)
    if grep -q 'live calls connected' <<< "$log"; then
        echo "The Agent runs release $release and is connected to Jadro."
        exit 0
    fi
    sleep 1
done
tail -n 15 <<< "$log"
echo "The Agent didn't connect; the lines above say why."
exit 1
