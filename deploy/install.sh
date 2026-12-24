#!/usr/bin/env bash
set -euo pipefail
if [[ "${EUID}" != 0 || "${1:-}" != --fresh-host || $# != 3 ]]; then
    echo "Usage: sudo bash deploy/install.sh --fresh-host RELEASE_ID RELEASE_BIN_DIR" >&2
    exit 2
fi
source /etc/os-release
[[ "$ID" == ubuntu && ( "$VERSION_ID" == 24.04 || "$VERSION_ID" == 26.04 ) ]] || { echo "Requires Ubuntu 24.04 or 26.04 LTS" >&2; exit 2; }
release=$2
[[ "$release" =~ ^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$ ]] || exit 2
bin_dir=$(realpath "$3")
for component in core agent; do
    test -f "$bin_dir/jadro-$component" && test -x "$bin_dir/jadro-$component"
done
script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
install -d -m 0755 /opt/jadro /opt/jadro/releases
install -d -m 0755 /etc/jadro
exec 9>/opt/jadro/.install.lock
flock -x 9
for component in core agent; do
    id "jadro-$component" >/dev/null 2>&1 ||
        useradd --system --user-group --no-create-home --shell /usr/sbin/nologin "jadro-$component"
    install -d -m 0750 -o root -g "jadro-$component" "/etc/jadro/$component"
    install -m 0644 "$script_dir/jadro-$component.service" /etc/systemd/system/
done
install -d -m 0755 /opt/jadro/tools
# The helper and the terminal are switched on by hand; see docs/system.md and docs/terminal.md.
install -m 0644 "$script_dir/jadro-shell.socket" "$script_dir/jadro-shell@.service" /etc/systemd/system/
install -m 0644 "$script_dir/jadro-helper.service" /etc/systemd/system/
[[ -e /etc/jadro/helper.conf ]] || install -m 0644 "$script_dir/helper.conf.example" /etc/jadro/helper.conf
install -m 0755 "$script_dir/backup.sh" /opt/jadro/tools/backup
install -m 0755 "$script_dir/backup-inventory.py" /opt/jadro/tools/backup-inventory.py
install -m 0755 "$script_dir/backup-offsite.sh" /opt/jadro/tools/backup-offsite
install -m 0755 "$script_dir/smart-collect.py" /opt/jadro/tools/smart-collect.py
install -m 0644 "$script_dir/jadro-smart.service" "$script_dir/jadro-smart.timer" /etc/systemd/system/
install -m 0644 "$script_dir/jadro-backup.service" "$script_dir/jadro-backup.timer" /etc/systemd/system/
install -d -m 0755 /etc/systemd/system/jadro-backup.timer.d
if [[ ! -d /var/lib/jadro-backup-status ]]; then
    install -d -m 0750 -o root -g jadro-core /var/lib/jadro-backup-status
fi
install -D -m 0755 "$script_dir/backup-schedule.py" /usr/local/libexec/jadro-backup-schedule.py
install -m 0644 "$script_dir/jadro-backup-schedule.service" "$script_dir/jadro-backup-schedule.path" /etc/systemd/system/
install -m 0644 "$script_dir/jadro-backup-request.service" "$script_dir/jadro-backup-request.path" /etc/systemd/system/
install -d -m 0770 -o root -g jadro-core /var/lib/jadro-backup-requests
[[ -e /etc/jadro/core.env ]] || install -m 0600 "$script_dir/../.env.example" /etc/jadro/core.env
[[ -e /etc/jadro/agent.env ]] || install -m 0600 "$script_dir/agent.env.example" /etc/jadro/agent.env
destination=/opt/jadro/releases/$release
install -d -m 0755 "$destination"
for component in core agent; do
    binary="jadro-$component"
    if [[ -e "$destination/$binary" ]]; then
        cmp -- "$bin_dir/$binary" "$destination/$binary"
    else
        install -m 0755 "$bin_dir/$binary" "$destination/$binary"
    fi
done
for program in jadro-helper jadro-shell; do
    if [[ -x "$bin_dir/$program" ]]; then
        install -m 0755 "$bin_dir/$program" "$destination/$program"
    fi
done
if [[ ! -L /opt/jadro/current ]]; then
    ln -s "$destination" /opt/jadro/current
elif [[ "$(readlink /opt/jadro/current)" != "$destination" ]]; then
    echo "Release staged. Follow the upgrade procedure to switch versions."
fi
systemctl daemon-reload
