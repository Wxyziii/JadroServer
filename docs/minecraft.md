# Minecraft workload profiles

Minecraft Java and Bedrock use the existing administrator workload endpoints.
Each host-approved template gets one container, an owned bridge network and a
named /data volume. Use separate template IDs for separate worlds. The daemon
must be rootless, enforce the existing resource controls, and run Docker Engine
28 or newer. The Agent publishes Java TCP 25565 or Bedrock UDP 19132 to an
explicit host port on IPv4 loopback. The host port and edition are host policy.
For supported port publishing behavior see the [Docker networking documentation](https://docs.docker.com/engine/network/port-publishing/).

Set the existing persistent_data flag and a minecraft object on each template.
For example, set edition to java, host_port to 25575 and eula_accepted to true
after accepting the [Minecraft EULA](https://www.minecraft.net/en-us/eula).
For Bedrock, use bedrock and a UDP host port such as 19142. Use at least 512 MiB
per instance and account for the existing aggregate template budgets. Use a
dedicated daemon with no unrelated workloads. Bridge networking permits outbound
connections as allowed by the host. LAN, tailnet and public ingress require
separate interface authorization and acceptance.

Build the runtime images locally from administrator-approved files, using a
digest-pinned BASE_IMAGE. Java needs a compatible JRE, a shell and a verified
server.jar. For vanilla, obtain the server jar from the
[official Java server download](https://www.minecraft.net/en-us/download/server).
The Bedrock build requires a compatible Linux base with the libraries required
by the chosen version and an unpacked official release in bedrock/. See the
[official Bedrock server download](https://www.minecraft.net/en-us/download/server/bedrock).
Use deploy/minecraft/java.Dockerfile or deploy/minecraft/bedrock.Dockerfile and
include the corresponding run script and run-with-console.sh in the build context. For a single daemon, configure the immutable local image ID reported by
`docker image inspect --format '{{.Id}}'`. For multiple Agents, publish the
image privately and pre-pull its digest reference on each approved host.
Preserve the upstream license terms. The repository ships no game binaries.

Use create, start, inspect, logs, stats, stop and remove through the existing
workload job API. Configure the same internal port in server.properties. The
runtime runs under UID/GID 65532. Removing the container keeps its named world
volume and network. Before changing the pinned image, stop and remove the old
container with its current template. Back up and rehearse restoring the world
under an isolated template before any production update.

The rootless CI fixture verifies TCP and UDP bindings, runtime restrictions,
container lifecycle and volume survival with a synthetic image. Running actual
Java and Bedrock servers and connecting real clients remain acceptance tasks.
Available templates are still discovered by ID. The frontend must wait for
the game inventory contract before exposing game-specific controls.

### Local acceptance without CI

The owner must accept the Minecraft EULA for the disposable server. Build the
official runtime images locally and install the Java and Bedrock protocol
clients in a test-only Node package directory. Run
`python3 scripts/minecraft/live-stage.py` with the edition, a local test image,
the package directory, a new evidence directory and an explicit staging socket.
The probe uses offline authentication only on randomized loopback ports. The
harness starts the official server, joins it with a protocol client, stops it
through the runtime console and hashes its world. It archives the stopped data
volume, restores to a new volume, compares every generated world file hash and
joins the restored server. Those archives are disposable evidence. Application
backup and restore still require an authorized JadroBackup integration.

The Bedrock fixture tests release 1.21.132.3 with the RakNet client protocol.
Current online Bedrock releases may require NetherNet and both TCP and UDP.
Keep the legacy UDP staging profile separate from modern online acceptance.
See the [Minecraft Bedrock setup guide](https://help.minecraft.net/hc/en-us/articles/49914677714957).

## Servers made from the app

This replaces the host-approved templates above for Java servers: no image has to be built and nothing is edited on the host for each server. The host administrator allows it once:

| Setting | Where | Meaning |
| --- | --- | --- |
| `JADRO_GAMES_MEMORY_MB` | Agent | Turns it on, and is the most memory all game servers get together |
| `JADRO_GAMES_NETWORKS` | Agent | `lan=ADDRESS,tailnet=ADDRESS`: the machine's private addresses to listen on. Public addresses are refused. Without it nobody can join. Each server listens on one of them: rootless Docker forwards every published address to the same address inside its namespace, so a port can be published on one address only |
| `JADRO_DOCKER_SOCKET` | Agent | The rootless daemon, as in [docker.md](docker.md) |
| `JADRO_GAMES_ROOT` | Core | A private folder for uploads, modpack archives and the CurseForge key, such as `/var/lib/jadro-core/games` |

Each server is the container `jadro-game-ID` with its own network, the volume `…-data` and the separate volume `…-backups`, which the game never sees. The image is the official `eclipse-temurin` JRE, resolved to its digest, with the Java version Mojang names for that release. The container runs as UID 65532 with a read-only system, no capabilities, and limits for memory and processes. Files are only touched by short-lived containers that see nothing but that server's volumes.

**Software** comes from Mojang, PaperMC, PurpurMC, FabricMC, MinecraftForge and NeoForged, and is checked against the hash the site publishes. FabricMC publishes none for its launcher, so that download relies on HTTPS. The catalog starts at 1.17 for Vanilla and 1.12.2 for Forge. Bedrock isn't offered here; its templates above still work.

**Joining from the internet.** Jadro opens nothing to the internet. To let anyone join, run a tunnel such as [playit.gg](https://playit.gg) on the host: install its agent, claim it in the browser, and create a Minecraft Java tunnel to the server's home-network address and port (for example `192.168.1.8:25565`). Then enter the address playit.gg gives, such as `name.joinmc.link`, as the server's public address (`public_address` in `PATCH /v1/games/servers/{id}`). Clients show it as the public address next to the home-network one. Anyone who knows it can try to join, so turn on the whitelist or keep online mode on.

**Starting and stopping.** Stopping sends the game's own `stop`, which saves the world, and waits 90 seconds. `stop` in Jadro's console ends the server for good; `/stop` typed by an operator in the game starts it again, because the container is meant to run. After three crashes within ten minutes Jadro stops trying and says so.

**Mods and modpacks** come from Modrinth, from CurseForge with the owner's key, or from uploaded files. Required dependencies are added, and the wrong loader or version is refused. Modpacks are `.mrpack` files and CurseForge's manifest zips; Quilt packs and CurseForge's separate server packs aren't supported. What the owner changes is kept when a pack is updated, and what can't be kept is listed in `problems`. Paths in archives are checked, links are refused and their unpacked size is limited.

**Backups** are kept beside the server on the same machine. While one is made the running server stops writing, then continues. Jadro makes one before updates, modpack changes and restores, keeps the newest 14 automatic ones, and never removes manual ones by itself. They don't protect against a lost disk: add the Docker volumes to the host's own backup for that.

**Removing** a server keeps its world and backups, and it can be brought back. `delete_data=true` with the server's name deletes them.

Mods are code from strangers. They can't reach the host's files or Docker, but the server has ordinary network access, which can include the home network. Use the host's firewall if that matters.

`python3 scripts/live_games.py CLIENT_JSON PART --accept-minecraft-eula` runs real servers on a disposable stack. Parts are independent and can run side by side.
