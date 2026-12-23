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
| `JADRO_GAMES_MEMORY_MB` | Agent | Turns it on, and is the most memory all running game servers get together. One server can be given all of it; whether it is free is checked when the server starts |
| `JADRO_GAMES_NETWORKS` | Agent | `lan=ADDRESS,tailnet=ADDRESS`: the machine's private addresses to listen on. Public addresses are refused. Without it nobody can join. Each server listens on one of them: rootless Docker forwards every published address to the same address inside its namespace, so a port can be published on one address only |
| `JADRO_DOCKER_SOCKET` | Agent | The rootless daemon, as in [docker.md](docker.md) |
| `JADRO_GAMES_ROOT` | Core | A private folder for uploads, modpack archives, the CurseForge key and playit's keys, such as `/var/lib/jadro-core/games` |

Each server is the container `jadro-game-ID` with its own network, the volume `…-data` and the separate volume `…-backups`, which the game never sees. The image is the official `eclipse-temurin` JRE, resolved to its digest, with the Java version Mojang names for that release. The container runs as UID 65532 with a read-only system, no capabilities, and limits for memory and processes. Files are only touched by short-lived containers that see nothing but that server's volumes.

**Software** comes from Mojang, PaperMC, PurpurMC, FabricMC, MinecraftForge and NeoForged, and is checked against the hash the site publishes. FabricMC publishes none for its launcher, so that download relies on HTTPS. The catalog starts at 1.17 for Vanilla and 1.12.2 for Forge. Bedrock isn't offered here; its templates above still work.

**Joining from the internet.** Jadro opens nothing to the internet. A server can be opened to anyone through [playit.gg](https://playit.gg): an administrator connects a machine once by approving a link there, and Core collects that machine's key itself and keeps it in `playit.json` under `JADRO_GAMES_ROOT`, readable for Core only. For each server with `playit` on, Core then makes one Minecraft Java tunnel named `jadro-ID` and shows its address; it only ever removes tunnels with such names. The Agent runs playit's own program, pinned to a digest, as the container `jadro-playit`: without capabilities, on a read-only file system, with no published port, and joined only to the networks of public servers. The key reaches it through a pipe into its volume, so it is in no argument or environment. A public server needs `online-mode`, which Core also puts back at every start, and gets the whitelist on; the owner can switch the whitelist off afterwards. Players come from playit's container, so the server sees one address for all of them: ban players by name, never with `ban-ip`. A tunnel of one's own still works by entering its address as `public_address`.

The [other games](#playit-for-the-other-games) work the same way, with rules of their own.

### playit for the other games

| Game | Tunnel | playit ports | Needs | Players enter |
| --- | --- | --- | --- | --- |
| Terraria | `terraria` | 1 | A password, because players are only known by name | The name and the port |
| Valheim | `valheim` | 2 | Crossplay off, because its code does the same | The numeric address |
| Project Zomboid | Custom UDP | 2 | A password, and a start afterwards | The numeric address, with *Use Steam Relay* off |
| Unturned | `unturned` | 2 | A login token, and a password or only allowed players | The numeric address |

A free playit account has 4 ports. While a server is open, a change that would leave it unprotected is refused. Core looks the numbers up, because these games resolve names badly, and keeps one as long as it stays valid. Zomboid tells players its own port, so before a start the server takes over its public one, also at home, and its tunnel follows. ARK stays on private networks. Checked with a stand-in for playit's service; playing through the real one is an acceptance task.

**Worlds.** An uploaded ZIP holds one world: the shallowest folder with `level.dat`. Core refuses unsafe paths, links, more than 24 GiB unpacked and worlds saved by a newer Minecraft than the server's. Paper and Purpur keep the Nether and the End beside the world; for the others they are moved inside it. The world is unpacked into `.jadro/tmp/world` and takes its place only when it is complete; one that it replaces is in the backup made just before.

**Files.** Everything in the server's folder can be listed, edited, sent, fetched, renamed and deleted, except Jadro's own `.jadro`. While the server runs, the world it plays, `server.properties` and `server.jar` can't be changed. Downloads of folders and worlds need an Agent that knows the `pack` call.

**Starting and stopping.** Stopping sends the game's own `stop`, which saves the world, and waits 90 seconds. `stop` in Jadro's console ends the server for good; `/stop` typed by an operator in the game starts it again, because the container is meant to run. After three crashes within ten minutes Jadro stops trying and says so.

**Memory.** This holds for every game, ARK included. A server above 92 % of its limit for a minute (96 % for Java, which fills its heap by design) gets a `memory_warning` of kind `high`. One that ran out gets kind `out` with the reason and a suggested limit, and nothing starts it again by itself with the same memory: not Docker, a home map's retries, a schedule, chat or someone joining. A person can. The Agent reads Docker's `oom` events, because Docker restarts a container at once and forgets why it ended; an older Agent only reports it for ARK maps and for servers that ended for good.

**Mods and modpacks** come from Modrinth, from CurseForge with the owner's key, or from uploaded files. Required dependencies are added, and the wrong loader or version is refused. Modpacks are `.mrpack` files and CurseForge's manifest zips; Ready-made server packs work too: ZIP files with a server's folder, without an index. Core finds Minecraft and the loader from the loader's libraries, its installer or the start scripts, installs that loader itself, and leaves out the pack's own loader, scripts, player lists, world and `server.properties`, except that `allow-flight` is taken over. Quilt packs aren't supported. What the owner changes is kept when a pack is updated, and what can't be kept is listed in `problems`. Paths in archives are checked, links are refused and their unpacked size is limited.

**Backups** are kept beside the server on the same machine. While one is made the running server stops writing, then continues. Jadro makes one before updates, modpack changes and restores, keeps the newest 14 automatic ones, and never removes manual ones by itself. They don't protect against a lost disk: add the Docker volumes to the host's own backup for that.

**Removing** a server keeps its world and backups, and it can be brought back. `delete_data=true` with the server's name deletes them.

Mods are code from strangers. They can't reach the host's files or Docker, but the server has ordinary network access, which can include the home network. Use the host's firewall if that matters.

`python3 scripts/live_games.py CLIENT_JSON PART --accept-minecraft-eula` runs real servers on a disposable stack. Parts are independent and can run side by side.
