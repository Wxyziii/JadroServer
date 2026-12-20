#!/bin/sh
set -eu
[ "${EULA:-}" = TRUE ] || exit 2
printf 'eula=true\n' > /data/eula.txt
if [ ! -e /data/server.properties ]; then
    printf 'server-port=25565\nonline-mode=true\nenable-rcon=false\n' > /data/server.properties
fi
exec /bin/sh /opt/minecraft/run-with-console.sh java -XX:MaxRAMPercentage=70.0 -jar /opt/minecraft/server.jar nogui
