#!/bin/sh
set -eu
[ "${EULA:-}" = TRUE ] || exit 2
export LD_LIBRARY_PATH=/opt/bedrock
exec /opt/bedrock/bedrock_server
