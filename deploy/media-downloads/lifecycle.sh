#!/usr/bin/env bash
set -euo pipefail

readonly disk=/srv/workloads
readonly project=jadro-media-downloads
readonly directory="$disk/$project"
readonly socket="/run/user/$(id -u)/docker.sock"

docker_local() {
    /usr/bin/docker --host "unix://$socket" "$@"
}

check_rootless() {
    [[ "$(id -u)" != 0 && -S "$socket" ]] || return 1
    timeout 3s /usr/bin/docker --host "unix://$socket" info --format '{{range .SecurityOptions}}{{println .}}{{end}}' | grep -Fx 'name=rootless' >/dev/null
}

check_storage() {
    [[ "${JADRO_MEDIA_WORKLOAD_UUID:-}" =~ ^[[:xdigit:]-]{36}$ ]]
    [[ "$(findmnt --noheadings --output UUID --mountpoint "$disk")" == "$JADRO_MEDIA_WORKLOAD_UUID" ]]
    [[ "$(realpath -e -- "$directory")" == "$directory" ]]
    [[ -f "$directory/compose.yaml" && ! -L "$directory/compose.yaml" ]]
    for folder in config config/qbittorrent config/prowlarr config/radarr config/sonarr downloads; do
        [[ -d "$directory/$folder" && ! -L "$directory/$folder" ]]
    done
}

compose() {
    docker_local compose --project-name "$project" --project-directory "$directory"         --file "$directory/compose.yaml" "$@"
}

case "${1:-}" in
    start)
        check_storage
        for attempt in {1..15}; do
            if check_rootless 2>/dev/null; then break; fi
            if [[ "$attempt" == 15 ]]; then echo 'Rootless Docker did not become ready.' >&2; exit 1; fi
            sleep 1
        done
        cd -- "$directory"
        compose up --detach --pull never --wait --wait-timeout 60
        ;;
    stop)
        check_rootless
        # Stop this fixed project even if the workload mount is unavailable.
        containers=$(docker_local ps --quiet --filter "label=com.docker.compose.project=$project")
        if [[ -n "$containers" ]]; then
            mapfile -t ids <<< "$containers"
            docker_local stop --time 15 "${ids[@]}" >/dev/null
        fi
        ;;
    *)
        echo 'Expected start or stop.' >&2
        exit 2
        ;;
esac
