#!/bin/sh
set -eu
[ "${EULA:-}" = TRUE ] || exit 2
export LD_LIBRARY_PATH=/opt/bedrock
exec /bin/sh /opt/minecraft/run-with-console.sh /opt/bedrock/bedrock_server
