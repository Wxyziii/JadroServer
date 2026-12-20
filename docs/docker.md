# Experimental rootless Docker workloads

A Linux Agent can advertise a small static set of locally approved Docker templates. Core exposes the template IDs to administrators. It queues operations for one machine and the Agent uses the existing authenticated lease. Jobs and results persist in SQLite. Jadro checks the configured daemon for rootless mode and cgroup CPU, memory and PID enforcement before advertising the capability.

Install a dedicated rootless Docker daemon with systemd and cgroup v2 delegation. Give the Agent access to that user's private /run/user/UID/docker.sock and no access to the system-wide Docker socket. Use a dedicated operating-system account, separate from Drive storage and Core credentials. Pull approved digest-pinned images locally before starting the Agent. Supply an absolute JADRO_DOCKER_TEMPLATES file and set JADRO_DOCKER_SOCKET to the rootless socket path. Keep the configuration under local administrator control. A failure to initialize Docker leaves the Agent available for normal monitoring. [Rootless Docker](https://docs.docker.com/engine/security/rootless/) Â· [Resource delegation](https://docs.docker.com/engine/security/rootless/tips/)

A template value has image, memory_mb, milli_cpus and optional restart_unless_stopped and persistent_data fields. The image is a repository followed by @sha256 and the approved digest. Template IDs are lowercase identifiers. One container is allowed per template on each machine. The Agent limits all configured templates to 4096 MiB and two CPUs in total. These are configuration limits and do not represent measured machine availability.

GET /v1/machines/ID/workloads lists advertised template IDs and operations. POST /v1/machines/ID/workloads/TEMPLATE/jobs accepts operation, which can be create, start, stop, restart, remove, inspect, logs or stats. Poll GET /v1/machines/ID/workload-jobs/JOB_ID for the result. GET /jobs/JOB_ID remains the diagnostic-only endpoint. Both Docker endpoints require an administrator. Existing job.updated WebSocket events carry state and job ID. An expired restart lease is marked failed to avoid automatic duplicate restarts.

Images run without network, as an unprivileged container user, with a read-only root filesystem, a size-limited temporary directory, dropped capabilities and bounded log files. The API accepts no arbitrary image, host volume, Docker socket, commands or port mappings. An existing container must match the template's ownership and configuration labels. Inspect returns container state including image-defined health where available. Logs are a bounded snapshot and stats come from a one-shot Docker sample. Workload execution stays on the selected Agent and running containers are supervised by Docker.

A template with persistent_data enabled gets an Engine-managed named volume at /data. The Agent checks the local driver, the absence of driver options and its ownership label. Removing its container preserves the named volume. Use vetted images that grant the container user access to /data. Registry management, private registry credentials, live log streaming, updates, volume backup/restore and a dynamic reservation scheduler remain planned. The current execution model is for non-networked workloads whose image supports these restrictions.

## Approved Compose templates

Set engine to compose in a host-approved template to create a single-service Compose project through the same typed create operation. Omitting engine preserves the standalone Engine path. Compose templates are advertised only when the Compose CLI plugin is available on the selected Agent. Jadro builds and validates the project from the pinned image and the existing resource and ownership rules. The API accepts template IDs and typed operations. It has no interface for uploading Compose files or supplying build contexts, environment values, secrets, commands, ports or host mounts.

Compose project and container names are derived from the template ID. Start, inspect, stop and remove use the same identity and job results as standalone templates. An optional external named data volume is verified through the Engine and survives removal. Multi-service projects and registry credential management remain pending.

### Pause and resume

Enable these controls only when the selected machine advertises pause and resume
in the operations array. Both actions use the existing administrator job API.
A direct request to a machine with an older Agent returns 409. A queued request
waits for an Agent that advertises support again after a downgrade.

These operations use Docker's pause and unpause controls for the verified
managed container ID. A repeated request succeeds when the running container is
already in the requested state. Containers that are absent or stopped fail the
job. The result contains JSON with a paused boolean. Job updates use the existing
WebSocket frame. Refresh inspect after the job succeeds. Pause freezes the game
process and does not replace a graceful stop or world backup.

### Per-machine inventory

GET /v1/machines/{machine}/workloads/inventory is administrator-only. It returns
the latest bounded inventory from that Agent. Each row identifies one approved
template, its engine and observed state. Minecraft rows also show edition and
the configured loopback host port and transport. The Agent checks ownership and
the template fingerprint before reporting a container as managed. A name
collision or mismatched fingerprint reports conflict. The response contains no
host paths, container environment or credentials.

Poll until the inventory is ready after connecting or after a job finishes.
Treat unsupported as an older Agent or a machine with workloads disabled.
Unavailable means the Agent reported a failed Docker scan. Stale means the last
snapshot is over six minutes old. Keep stale rows visibly marked and never
infer absence from unavailable data. Existing job.updated events can trigger a
refresh, but a snapshot may arrive on the following Agent poll. See the
container_inventory fixture for the app response shape.

## Live container management

Templates stay as they are. A host administrator can additionally let Jadro manage every container of the same rootless daemon:

| Agent setting | Meaning |
| --- | --- |
| `JADRO_DOCKER_SOCKET` | The rootless socket, as for templates |
| `JADRO_DOCKER_MANAGE=1` | Containers, images, volumes, networks and Compose projects |
| `JADRO_DOCKER_CONSOLE=1` | A shell inside containers, only together with the line above |
| `JADRO_DOCKER_PUBLISH` | The one address ports are published on. Default `127.0.0.1` |
| `JADRO_DOCKER_FOLDERS` | Colon-separated host folders that containers may mount. Default none |

**Name lookups.** On a host that uses systemd-resolved, the rootless daemon's own DNS forwards to `127.0.0.53`, which rootlesskit can't reach with `--disable-host-loopback`. Containers on the default bridge still resolve names, but those on their own network, such as every game server, don't. Give the daemon the upstream servers from `/run/systemd/resolve/resolv.conf` in `~/.config/docker/daemon.json` of the daemon's user, for example `"dns": ["192.168.1.1"]`, restart it, and create the containers again (a server's network setting does that). Containers without a restart policy stay stopped after the restart.

It needs Docker 25 or newer in rootless mode with working memory, swap, CPU and PID limits, and the Compose plugin for projects. Without these the Agent logs why and leaves the feature off. The account reports `containers.view`, `containers.manage` and `containers.console` to administrators once a machine has offered them. The routes are below `/v1/machines/{machine}/docker` in the OpenAPI document.

**Refused, for new containers and Compose files alike:** privileged mode, added capabilities, devices, the host's network, PID, IPC or UTS namespace, the Docker socket and any folder that isn't listed (links are resolved first), volumes, names and labels that belong to Jadro. New containers get `no-new-privileges`, a PID limit and bounded logs. Compose files may not use `include`, `extends`, `env_file`, `build` or files for configs and secrets, because those read the Agent's own files. The Agent runs only the normalized result it checked, with an empty environment.

Core stores Compose files with a revision. Projects that were started elsewhere are listed and can be started and stopped, not edited. Values of variables whose names look like secrets are never returned. Removing a container keeps its named volumes; removing a volume deletes its data.

A whole-daemon view means: use a daemon of its own for Jadro if other people's containers must stay out of reach.

`python3 scripts/live_containers.py CLIENT_JSON` checks all of this against a stack from `scripts/dev.py` on a Linux machine with a disposable rootless daemon.
