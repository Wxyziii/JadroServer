# Handoff: live containers and games

Written by Claude on 20 December 2026, with the owner's permission to work in this repository. Based on
`codex/minecraft-live-acceptance` (44f36b6), which sits on #91, #92 and #93. Those need to merge first.

**What it adds:** [docker.md](docker.md#live-container-management), [minecraft.md](minecraft.md#servers-made-from-the-app),
ADR 4 in [architecture.md](architecture.md), migration 0027, the crates JadroLink and JadroGames, and the
routes in `openapi.json`. Everything is off until the host administrator enables it.

## Checked

On a disposable Ubuntu 24.04 machine (ARM) with rootless Docker 29:

- `scripts/live_containers.py`, and a machine whose credential was revoked getting no more requests.
- `scripts/live_games.py`: Paper, Fabric, NeoForge, a Modrinth modpack with an update, Vanilla, Purpur, Forge 1.20.1 and 1.16.5.
- Core and the Agent killed while a game ran: the game kept running, and saving was turned on again.
- A scheduled command, backup and restart.
- JadroApp's client code against the same stack.
- `scripts/smoke.py` on that machine, and formatting, Clippy and the workspace tests on macOS.

## Not checked

- x86-64, the production server, Windows, and a Minecraft player joining.
- CurseForge: nothing was ever sent to it, as it needs the owner's key. Only the manifest parser has a test.
- Independent review. This is security-sensitive: start with `JadroLink/src/hub.rs`,
  `JadroContainers/src/contract.rs` (`Draft::problem`, `compose_problem`) and `host.rs`.

## Open

- **A backup failed once** with "The server didn't confirm that it saved the world". More than twenty
  later backups worked and the cause is unknown. Nothing was lost: saving was turned on again. Core now repeats
  the request every 20 seconds and logs the server's last lines if it still gives up.
- **A connection was closed early once**, twice in a row, in `live_containers.py`. Not seen again.
- **The Agent can hang on a dead mount.** It stopped in `statfs` while the test machine's shared
  folder was stuck, most likely in JadroMonitor's disk sampling. The Agent has one thread, so a
  stuck network share stops telemetry, jobs and live calls together. JadroMonitor is unchanged here.
- `scripts/smoke.py` fails on macOS with Python 3.13, which rejects its test CA (Missing Authority Key
  Identifier).
- Household access, Bedrock, the files scope for Drive, ticks per second and ARK aren't built.
