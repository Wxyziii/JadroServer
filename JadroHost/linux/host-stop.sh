#!/usr/bin/env bash
# Saves and stops every map, so Linux can be shut down without losing anything.
set -uo pipefail
account=jadro-docker; uid=$(id -u "$account")
docker=(sudo -u "$account" env "DOCKER_HOST=unix:///run/user/$uid/docker.sock" docker)
cd /
systemctl stop jadro-agent.service
running=$("${docker[@]}" ps -q --filter label=org.jadro.ark.cluster)
[[ -z $running ]] || "${docker[@]}" stop -t 300 $running >/dev/null
echo "Stopped $(wc -w <<< "$running") maps"
