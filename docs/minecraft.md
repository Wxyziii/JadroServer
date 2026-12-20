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
