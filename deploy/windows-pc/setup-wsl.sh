#!/usr/bin/env bash
# Inside Ubuntu on WSL2, as root: rootless Docker for a dedicated user, and the Jadro Agent with
# game servers on, enrolled with your Jadro server over Tailscale. setup-pc.ps1 runs this; it can
# also run alone: sudo bash setup-wsl.sh. Run it again any time; it keeps what is already there.
#
# Settings, from the environment or the defaults:
#   JADRO_SERVER       Core over Tailscale, always needed
#   JADRO_MACHINE_NAME how the PC shows in Jadro, default the Windows computer name
#   JADRO_GAMES_MB     memory for game servers, default three quarters of what WSL has
#   JADRO_NETWORKS     where maps listen, default the home network address
#   JADRO_PREPARE      set: only install Docker, which needs no server yet
#   JADRO_DNS          the name server containers use, default 192.168.1.1
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
server=${JADRO_SERVER:-}
[[ -n $server || -n ${JADRO_PREPARE:-} ]] || { echo "Give the Tailscale address of the Jadro server in JADRO_SERVER."; exit 1; }
dns=${JADRO_DNS:-192.168.1.1}
[[ $EUID == 0 ]] || { echo "Run this as root."; exit 1; }
[[ $(uname -m) == x86_64 || -n ${JADRO_TEST_ANY_CPU:-} ]] || { echo "Jadro's ARK maps need an x86-64 PC."; exit 1; }

if [[ $(ps -p 1 -o comm=) != systemd ]]; then
    printf '[boot]\nsystemd=true\n' > /etc/wsl.conf
    echo "Turned on systemd for WSL. In Windows run: wsl --shutdown   then run this again."
    exit 3
fi

if [[ -z ${JADRO_PREPARE:-} ]]; then
# Where maps listen. Given by host-setup.sh; otherwise the PC's home network address, which
# mirrored networking shows here.
networks=${JADRO_NETWORKS:-}
if [[ -z $networks ]]; then
    lan=$(ip -4 -o addr show scope global | awk '{print $4}' | cut -d/ -f1 | grep -E '^(192\.168|10\.|172\.(1[6-9]|2[0-9]|3[01]))\.' | grep -v '^172\.17\.' | head -1 || true)
    [[ -n $lan ]] || { echo "No home network address. Set networkingMode=mirrored in .wslconfig (setup-pc.ps1 does)."; exit 1; }
    networks=lan=$lan
fi
[[ $server == localhost ]] || ping -c1 -W3 "$server" >/dev/null || { echo "Can't reach $server. Is Tailscale on in Windows?"; exit 1; }
echo "Maps listen on: $networks"
fi

echo "== Docker (rootless)"
export DEBIAN_FRONTEND=noninteractive
if ! command -v dockerd-rootless-setuptool.sh >/dev/null; then
    install -d -m 0755 /etc/apt/keyrings
    curl -fsSL https://download.docker.com/linux/ubuntu/gpg -o /etc/apt/keyrings/docker.asc
    chmod 0644 /etc/apt/keyrings/docker.asc
    cat > /etc/apt/sources.list.d/docker.sources <<EOF
Types: deb
URIs: https://download.docker.com/linux/ubuntu
Suites: $(. /etc/os-release && echo "$VERSION_CODENAME")
Components: stable
Architectures: $(dpkg --print-architecture)
Signed-By: /etc/apt/keyrings/docker.asc
EOF
    apt-get update -qq
    apt-get install -y -qq docker-ce docker-ce-cli containerd.io docker-ce-rootless-extras docker-compose-plugin >/dev/null
fi
for package in uidmap dbus-user-session slirp4netns fuse-overlayfs acl curl; do
    dpkg-query -W -f '${Status}' "$package" 2>/dev/null | grep -q 'ok installed' && continue
    apt-get update -qq
    apt-get install -y -qq uidmap dbus-user-session slirp4netns fuse-overlayfs acl curl >/dev/null
    break
done
# Only the rootless daemon below runs containers.
systemctl disable --now docker.service docker.socket containerd.service >/dev/null 2>&1 || true

id jadro-agent >/dev/null 2>&1 || useradd --system --no-create-home --shell /usr/sbin/nologin jadro-agent
account=jadro-docker
id "$account" >/dev/null 2>&1 || useradd --create-home --home-dir /srv/jadro-docker --shell /usr/sbin/nologin "$account"
uid=$(id -u "$account")
runtime=/run/user/$uid
home=$(getent passwd "$account" | cut -d: -f6)
install -d "/etc/systemd/system/user@$uid.service.d"
printf '[Service]\nDelegate=cpu cpuset io memory pids\n' > "/etc/systemd/system/user@$uid.service.d/jadro.conf"
systemctl daemon-reload
loginctl enable-linger "$account"
systemctl start "user@$uid.service"
as_docker=(sudo -u "$account" -H env -i "HOME=$home" "USER=$account" "LOGNAME=$account"
    PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin
    "XDG_RUNTIME_DIR=$runtime" "DBUS_SESSION_BUS_ADDRESS=unix:path=$runtime/bus")
# Docker is only started again when its settings changed or it doesn't answer: that stops maps.
changed=false
keep() { # keep FILE TEXT: writes it as Docker's user when it differs
    local now; now=$(cat "$1" 2>/dev/null || true)
    [[ $now == "$2" ]] && return
    sudo -u "$account" mkdir -p "$(dirname "$1")"
    printf '%s\n' "$2" | sudo -u "$account" tee "$1" >/dev/null
    changed=true
}
answers() { [[ -S $runtime/docker.sock ]] && timeout 10 "${as_docker[@]}" docker --host "unix://$runtime/docker.sock" info >/dev/null 2>&1; }
keep "$home/.config/docker/daemon.json" "{\"dns\": [\"$dns\"]}"
if [[ ! -f $home/.config/systemd/user/docker.service ]]; then
    "${as_docker[@]}" bash -c 'cd "$HOME" && dockerd-rootless-setuptool.sh install --force' >/dev/null
    changed=true
fi
# Docker makes its socket again at every start; its owner hands it to the Agent each time.
keep "$home/.config/systemd/user/docker.service.d/jadro.conf" '[Service]
ExecStartPost=/bin/sh -c "for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do test -S %t/docker.sock && break; sleep 1; done; setfacl -m u:jadro-agent:rw %t/docker.sock"'
"${as_docker[@]}" systemctl --user daemon-reload
"${as_docker[@]}" systemctl --user enable docker.service >/dev/null 2>&1
if [[ $changed == true ]] || ! answers; then "${as_docker[@]}" systemctl --user restart docker.service; fi
for i in $(seq 1 20); do [[ -S $runtime/docker.sock ]] && break; sleep 1; done
"${as_docker[@]}" docker --host "unix://$runtime/docker.sock" info --format 'Rootless Docker {{.ServerVersion}}, cgroup {{.CgroupVersion}}'

[[ -z ${JADRO_PREPARE:-} ]] || exit 0

echo "== Jadro Agent"
# The Agent reaches the rootless socket and nothing else of that user.
setfacl -m u:jadro-agent:x "$runtime"
setfacl -m u:jadro-agent:rw "$runtime/docker.sock"
release=$(cat "$here/release")
install -d -m 0755 "/opt/jadro/releases/$release"
install -m 0755 "$here/jadro-agent" "/opt/jadro/releases/$release/jadro-agent"
ln -sfn "/opt/jadro/releases/$release" /opt/jadro/current
install -d -m 0750 -o jadro-agent -g jadro-agent /etc/jadro/agent
install -m 0644 "$here/ca.pem" /etc/jadro/agent/ca.pem
# The Agent's own lasting key, made here once; Core only ever learns its hash.
etc=/etc/jadro/agent
if [[ ! -s $etc/agent-token ]]; then
    (umask 077; od -An -N32 -tx1 /dev/urandom | tr -d ' \n' > "$etc/agent-token")
    chown jadro-agent:jadro-agent "$etc/agent-token"
fi
# The enrollment token introduces that key to Core: 64 characters, once, within 15 minutes.
if [[ ! -e $etc/enrolled ]]; then
    token=${JADRO_ENROLL_TOKEN:-}
    while [[ ! $token =~ ^[0-9a-f]{64}$ ]]; do
        [[ -z $token ]] || echo "That isn't an enrollment token: it has 64 characters, only 0-9 and a-f."
        read -r -s -p "Enrollment token from the Jadro Mac app (Machines, then +): " token || { echo; echo "No enrollment token given."; exit 1; }
        echo
        token=$(printf '%s' "$token" | tr -d '[:space:]')
    done
    (umask 077; printf '%s' "$token" > "$etc/enroll-token")
    chown jadro-agent:jadro-agent "$etc/enroll-token"
fi
total=$(awk '/MemTotal/ {print int($2/1024)}' /proc/meminfo)
games=${JADRO_GAMES_MB:-$(( total * 3 / 4 ))}
name=${JADRO_MACHINE_NAME:-$(powershell.exe -NoProfile -Command '$env:COMPUTERNAME' 2>/dev/null | tr -d '\r' || hostname)}
cat > /etc/jadro/agent.env <<EOF
JADRO_GRPC_URL=https://$server:8444
JADRO_TLS_CA=/etc/jadro/agent/ca.pem
JADRO_AGENT_TOKEN_FILE=/etc/jadro/agent/agent-token
JADRO_ENROLL_TOKEN_FILE=/etc/jadro/agent/enroll-token
JADRO_MACHINE_NAME=$name
JADRO_SAMPLE_SECONDS=10
JADRO_DOCKER_SOCKET=$runtime/docker.sock
JADRO_GAMES_MEMORY_MB=$games
JADRO_GAMES_NETWORKS=$networks
EOF
chmod 0640 /etc/jadro/agent.env; chown root:jadro-agent /etc/jadro/agent.env
# /run/user is made again at every start of Linux, and the socket at every start of Docker. This is
# a service of its own because the Agent's sees that folder read-only, even in its "+" commands.
cat > /etc/systemd/system/jadro-agent-access.service <<EOF
[Unit]
Description=Let the Jadro Agent use rootless Docker
After=user@$uid.service
Wants=user@$uid.service

[Service]
Type=oneshot
ExecStart=/bin/sh -c "i=0; while ! test -S $runtime/docker.sock && test \$\$i -lt 60; do i=\$\$((i+1)); sleep 1; done; setfacl -m u:jadro-agent:x $runtime && setfacl -m u:jadro-agent:rw $runtime/docker.sock"
EOF
cat > /etc/systemd/system/jadro-agent.service <<EOF
[Unit]
Description=Jadro Agent
After=network-online.target user@$uid.service jadro-agent-access.service
Wants=network-online.target user@$uid.service jadro-agent-access.service

[Service]
User=jadro-agent
Group=jadro-agent
EnvironmentFile=/etc/jadro/agent.env
# Not ready yet: it fails here and tries again, with jadro-agent-access.service before it.
ExecStartPre=/bin/sh -c "test -r $runtime/docker.sock && test -w $runtime/docker.sock"
ExecStart=/opt/jadro/current/jadro-agent
Restart=on-failure
RestartSec=10
UMask=0077
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=/etc/jadro/agent
ProtectHome=tmpfs
BindReadOnlyPaths=-$runtime
PrivateTmp=yes
CapabilityBoundingSet=

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload
systemctl enable jadro-agent.service >/dev/null 2>&1
since=$(date '+%Y-%m-%d %H:%M:%S')
systemctl restart jadro-agent.service
log() { journalctl -u jadro-agent --since "$since" --no-pager -o cat; }
for _ in $(seq 1 45); do
    if grep -q 'connected to core' <<< "$(log)"; then
        touch "$etc/enrolled"
        rm -f "$etc/enroll-token"
        echo "The Agent is connected to Jadro as \"$name\", with $games MB for games on $networks."
        exit 0
    fi
    grep -q 'enrollment failed' <<< "$(log)" && break
    sleep 1
done
log | tail -n 15
echo "The Agent didn't connect; the lines above say why. For a new try, make a new token and run this again."
exit 1
