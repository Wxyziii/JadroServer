#!/bin/sh
# Feed a graceful stop to the dedicated server when Docker sends SIGTERM.
set -eu
console_dir=$(mktemp -d /tmp/jadro-minecraft.XXXXXXXX)
mkfifo "$console_dir/input"
exec 3<>"$console_dir/input"
pending_stop=0
server_pid=
stop() {
    if [ -z "$server_pid" ]; then
        pending_stop=1
        return
    fi
    trap '' TERM INT
    printf 'stop\n' >&3
    wait "$server_pid"
    exit "$?"
}
trap stop TERM INT
"$@" <&3 3>&- &
server_pid=$!
[ "$pending_stop" -eq 0 ] || stop
wait "$server_pid"
