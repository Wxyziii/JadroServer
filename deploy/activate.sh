#!/usr/bin/env bash
set -euo pipefail
if [[ "$EUID" != 0 || $# != 3 ]]; then
    echo "Usage: sudo bash deploy/activate.sh RELEASE_ID HTTPS_READINESS_URL CA_FILE" >&2
    exit 2
fi
source /etc/os-release
[[ "$ID" == ubuntu && ( "$VERSION_ID" == 24.04 || "$VERSION_ID" == 26.04 ) ]] || exit 2
release=$1
[[ "$release" =~ ^[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}$ ]] || exit 2
[[ "$2" == https://* ]] || exit 2
test -r "$3"
base=/opt/jadro
destination="$base/releases/$release"
test -x "$destination/jadro-core"
test -x "$destination/jadro-agent"
exec 9>"$base/.install.lock"
flock -x 9
umask 077
work=$(mktemp -d "$base/.activate.XXXXXX")
trap 'rmdir -- "$work"' EXIT

systemctl stop jadro-agent jadro-core
ln -s "$destination" "$work/current"
mv -Tf -- "$work/current" "$base/current"
if systemctl start jadro-core && curl --silent --show-error --fail --retry 10 \
    --retry-connrefused --retry-delay 1 --retry-max-time 30 --max-time 3 --cacert "$3" "$2"; then
    systemctl start jadro-agent
else
    systemctl stop jadro-core
    echo "Core readiness failed. Restore the pre-upgrade database if needed before activating the prior release." >&2
    exit 1
fi
