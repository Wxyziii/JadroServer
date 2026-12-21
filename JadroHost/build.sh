#!/usr/bin/env bash
# Builds JadroHost.exe on Linux (x86-64) with mingw-w64. The Agent for the friend's Linux comes
# from the release that Core runs: build.sh JADRO_AGENT RELEASE_ID
set -euo pipefail
cd "$(dirname "$0")"
mkdir -p payload
cp "$1" payload/jadro-agent
printf '%s\n' "$2" > payload/release
# "cargo test" runs on macOS or Windows; on Linux the window toolkit would need a desktop.
cargo build --release --target x86_64-pc-windows-gnu
ls -l "${CARGO_TARGET_DIR:-target}/x86_64-pc-windows-gnu/release/jadro-host.exe"
