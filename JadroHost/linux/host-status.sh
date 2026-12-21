#!/usr/bin/env bash
# One line of JSON for the app: is the Agent connected, and which maps run.
account=jadro-docker; uid=$(id -u "$account" 2>/dev/null) || { echo '{"agent":false,"maps":0}'; exit 0; }
cd /
maps=$(sudo -u "$account" env "DOCKER_HOST=unix:///run/user/$uid/docker.sock" docker ps -q --filter label=org.jadro.ark.cluster 2>/dev/null | wc -l)
agent=false
if systemctl is-active -q jadro-agent.service; then
    last=$(journalctl -u jadro-agent --since -30min --no-pager -o cat | grep -E 'live calls connected|request failed|lost' | tail -1)
    [[ $last == *failed* || $last == *lost* ]] || agent=true
fi
echo "{\"agent\":$agent,\"maps\":$((maps))}"
