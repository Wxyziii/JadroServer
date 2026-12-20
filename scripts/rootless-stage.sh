#!/usr/bin/env bash
set -euo pipefail
[[ "${GITHUB_ACTIONS:-}" == true && "${RUNNER_ENVIRONMENT:-}" == github-hosted && "$EUID" != 0 ]] || exit 2
if ! command -v dockerd-rootless-setuptool.sh >/dev/null; then
    sudo install -d -m 0755 /etc/apt/keyrings
    curl -fsSL https://download.docker.com/linux/ubuntu/gpg |
        sudo tee /etc/apt/keyrings/jadro-docker-ci.asc >/dev/null
    sudo chmod 0644 /etc/apt/keyrings/jadro-docker-ci.asc
    sudo tee /etc/apt/sources.list.d/jadro-docker-ci.sources >/dev/null <<EOF
Types: deb
URIs: https://download.docker.com/linux/ubuntu
Suites: noble
Components: stable
Architectures: $(dpkg --print-architecture)
Signed-By: /etc/apt/keyrings/jadro-docker-ci.asc
EOF
    sudo apt-get update -qq
    sudo apt-get install -y -qq docker-ce-rootless-extras
fi
sudo apt-get install -y -qq uidmap dbus-user-session slirp4netns fuse-overlayfs
if ! docker compose version --short; then
    sudo apt-get install -y -qq docker-compose-plugin
fi
account=jadro-docker-ci
sudo useradd --create-home --shell /bin/bash "$account"
uid=$(id -u "$account")
runtime=/run/user/$uid
account_home=$(getent passwd "$account" | cut -d: -f6)
delegate="/etc/systemd/system/user@$uid.service.d"
sudo install -d "$delegate"
printf '[Service]\nDelegate=cpu cpuset io memory pids\n' | sudo tee "$delegate/jadro.conf" >/dev/null
sudo systemctl daemon-reload
sudo loginctl enable-linger "$account"
sudo systemctl start "user@$uid.service"
rootless=(sudo -u "$account" -H env -i
    "HOME=$account_home" "USER=$account" "LOGNAME=$account"
    PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
    "XDG_CONFIG_HOME=$account_home/.config" "XDG_DATA_HOME=$account_home/.local/share"
    "XDG_RUNTIME_DIR=$runtime" "DBUS_SESSION_BUS_ADDRESS=unix:path=$runtime/bus")
cleanup() {
    "${rootless[@]}" systemctl --user stop docker.service || true
    sudo loginctl disable-linger "$account" || true
}
trap cleanup EXIT
"${rootless[@]}" test -w "$runtime"
"${rootless[@]}" bash -c '
    config="$XDG_CONFIG_HOME/systemd/user/docker.service.d"
    mkdir -p "$config"
    {
        printf "[Service]\n"
        printf "Environment=%s\n" "HOME=$HOME" "XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" \
            "XDG_CONFIG_HOME=$HOME/.config" "XDG_DATA_HOME=$HOME/.local/share" \
            "XDG_STATE_HOME=$HOME/.local/state" "XDG_CACHE_HOME=$HOME/.cache"
        printf "UnsetEnvironment=DOCKER_CONFIG DOCKER_HOST DOCKER_CONTEXT\n"
    } > "$config/staging.conf"
'
if ! "${rootless[@]}" bash -c 'cd -- "$HOME"; exec /usr/bin/dockerd-rootless-setuptool.sh install --force'; then
    sudo journalctl "_UID=$uid" _SYSTEMD_USER_UNIT=docker.service --no-pager -n 60
    exit 1
fi
socket="$runtime/docker.sock"
docker=( "${rootless[@]}" /usr/bin/docker --host "unix://$socket" )
for attempt in {1..15}; do
    "${docker[@]}" info >/dev/null 2>&1 && break
    sleep 1
done
"${docker[@]}" info --format '{{json .SecurityOptions}}'
"${docker[@]}" pull registry.k8s.io/pause:3.10
image=$("${docker[@]}" image inspect --format '{{index .RepoDigests 0}}' registry.k8s.io/pause:3.10)
cargo build --locked
test_dir="$account_home/jadro-ci"
sudo install -d -m 0700 -o "$account" -g "$account" "$test_dir"
sudo install -m 0755 target/debug/jadro-core target/debug/jadro-agent "$test_dir/"
sudo install -m 0644 scripts/smoke.py "$test_dir/"
sudo install -D -m 0644 scripts/fixtures/thumbnail-fixture.heic "$test_dir/fixtures/thumbnail-fixture.heic"
"${rootless[@]}" "JADRO_DOCKER_SOCKET=$socket" "JADRO_TEST_DOCKER_IMAGE=$image" \
    "JADRO_TEST_MINECRAFT_PROFILE=1" python3 "$test_dir/smoke.py" "$test_dir"
