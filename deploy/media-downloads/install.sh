#!/usr/bin/env bash
set -euo pipefail
if [[ "$EUID" != 0 || "$#" != 2 ]]; then
    echo 'Usage as root: install.sh ROOTLESS_DOCKER_USER WORKLOAD_FILESYSTEM_UUID' >&2
    exit 2
fi

readonly user=$1
readonly uuid=$2
readonly uid=$(id -u "$user")
readonly disk=/srv/workloads
readonly directory="$disk/jadro-media-downloads"
readonly socket="/run/user/$uid/docker.sock"
readonly source=$(dirname "$(realpath -- "$0")")

[[ "$uid" =~ ^[1-9][0-9]*$ && -S "$socket" ]]
[[ "$uuid" =~ ^[[:xdigit:]-]{36}$ && "$(findmnt -rn -o UUID --mountpoint "$disk")" == "$uuid" ]]
docker_local() {
    runuser -u "$user" -- /usr/bin/docker --host "unix://$socket" "$@"
}
docker_local info --format '{{range .SecurityOptions}}{{println .}}{{end}}' | grep -Fx 'name=rootless' >/dev/null
daemon=$(ps -C dockerd -o pid=,euid= | awk -v uid="$uid" '$2==uid {print $1}')
[[ "$daemon" =~ ^[1-9][0-9]*$ ]]
mapped_uid=$(awk '$1<=1000 && $1+$3>1000 {print $2+1000-$1}' "/proc/$daemon/uid_map")
mapped_gid=$(awk '$1<=1000 && $1+$3>1000 {print $2+1000-$1}' "/proc/$daemon/gid_map")
[[ "$mapped_uid" =~ ^[1-9][0-9]*$ && "$mapped_gid" =~ ^[1-9][0-9]*$ ]]

ensure_directory() {
    local path=$1 owner=$2 group=$3 mode=$4
    if [[ -e "$path" || -L "$path" ]]; then
        [[ -d "$path" && ! -L "$path" && "$(stat -c '%u:%g:%a' "$path")" == "$owner:$group:$mode" ]]
    else
        install -d -m "$mode" -o "$owner" -g "$group" -- "$path"
    fi
}
install_matching() {
    local file=$1 target=$2 mode=$3
    if [[ -e "$target" || -L "$target" ]]; then
        [[ -f "$target" && ! -L "$target" && "$(stat -c '%u:%g:%a' "$target")" == "0:0:$mode" ]]
        cmp -- "$file" "$target"
    else
        install -D -m "$mode" -o root -g root -- "$file" "$target"
    fi
}

ensure_directory "$directory" 0 0 755
ensure_directory "$directory/config" 0 0 755
for name in qbittorrent prowlarr radarr sonarr; do
    ensure_directory "$directory/config/$name" "$mapped_uid" "$mapped_gid" 700
done
ensure_directory "$directory/downloads" "$mapped_uid" "$mapped_gid" 700
install_matching "$source/compose.yaml" "$directory/compose.yaml" 644

env_file=$(mktemp)
trap 'rm -f -- "$env_file"' EXIT
printf 'JADRO_MEDIA_WORKLOAD_UUID=%s\n' "$uuid" > "$env_file"
install_matching "$env_file" /etc/jadro/media-downloads.env 600
install_matching "$source/lifecycle.sh" /usr/local/libexec/jadro-media-downloads 755
install_matching "$source/jadro-media-downloads@.service" /etc/systemd/system/jadro-media-downloads@.service 644

cd -- "$directory"
docker_local compose --project-name jadro-media-downloads config --quiet
unit="jadro-media-downloads@$uid.service"
systemctl daemon-reload
systemctl start "$unit"
systemctl enable "$unit"
systemctl is-active --quiet "$unit"
