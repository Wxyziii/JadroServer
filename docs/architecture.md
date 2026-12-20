# Architecture and decisions

Clients use HTTPS and WSS to reach Core. Agents dial Core over TLS gRPC. Core owns the database and queue. Agent collects inventory locally and maps a typed job action to a compiled implementation.


## Backend packages

The root Cargo workspace builds two executables. Core owns the HTTPS, WebSocket and gRPC listeners. Agent connects outbound and runs machine-local jobs. The remaining packages are libraries linked into one or both executables.

| Folder | Responsibility |
| --- | --- |
| JadroCore | Service startup, REST and WebSocket orchestration, Agent gateway, leases and background maintenance |
| JadroAgent | Enrollment and credentials, polling, and dispatch to typed executors |
| JadroIdentity | Operator login and sessions, machine permissions and credentials |
| JadroDrive | Operator workspaces, uploads, downloads, search, quota, recycle and file events |
| JadroContainers | Typed workload contract, Docker execution, live container management and the host side of game servers |
| JadroGames | Game servers: records, official downloads, mods and modpacks, settings, backups and schedules (Core only) |
| JadroLink | Live calls between Core and its Agents, and the jobs that report on them |
| JadroBackup | Backup status HTTP endpoint; host backup and restore scripts live in deploy/ |
| JadroMonitor | Hardware, SMART and service telemetry |
| JadroNetwork | Connection admission for Core's HTTPS and gRPC listeners |
| JadroDatabase | SQLite connection policy, embedded migrations and audit writes |
| JadroProtocol | Rust bindings generated from the shared proto/agent.proto contract |
| JadroCommon | Runtime initialization, secret and token helpers, and shared HTTP errors |

Core mounts Identity, Drive and Backup routes. Drive asks Core for the active operator ID through a narrow interface so it can enforce workspace isolation. Agent uses Monitor and Containers without linking Core. Core and Agent both use Protocol. The repository root keeps the canonical API and event docs, deterministic fixtures, protobuf definitions, and applied SQL migrations in their existing locations.

Run a focused suite with `cargo test --locked -p jadro-drive` or test every crate with `cargo test --workspace --locked`.

## ADR 1 · One Core, outbound Agent polling

Remote Linux and Windows Agents initiate their own connections. A poll submits telemetry and claims at most one job. Run workloads under independent supervisors when adding orchestration so they survive Core downtime.

## ADR 2 · SQLite WAL and leases

Core runs embedded SQLx migrations, enables WAL and foreign keys and sets a five-second busy timeout. Keep the database on local OS storage and use SQLite online backup for live copies. Machines and enrollment record identity and hashes. Grants record capabilities, scope and expiry. Samples use a monotonic ID and server timestamp. Defaults are 14 days of telemetry and five-minute cleanup. Jobs allow 100 pending entries per machine, one active lease and up to three attempts. Lease recovery happens when the Agent polls. Audit entries and job transitions commit together. Completed job and audit archival is pending.

## ADR 3 · Typed job boundary

The only job implementation reads system data using sysinfo. Job input carries no program or argument list. Disruptive jobs need action-specific idempotency and narrowly scoped privileges. HomeOps informed the planned temporary-upload, recycle and bounded-listing design. Its path-based resolver needs review before use with concurrent Samba and Syncthing writers. The archived portal and HomeOps informed migration and service layout.

## ADR 4 · Live calls beside the polling queue

The polling queue runs one leased job at a time and returns at most 8 KB, which suits template jobs and survives restarts. Logs, consoles, file transfers and inventories need more. An Agent whose host allows live management opens a second outbound connection with two RPCs. `Listen` announces what the host allows and waits. For each request Core sends a call ID, and the Agent opens a `Serve` stream for it, so flow control and cancellation belong to one call. The machine never listens on a port for Core.

Calls are typed (`jadro_containers::contract::Call`). The Agent checks every argument again and refuses what its host didn't enable, so a compromised Core can't reach beyond those operations. Only the machine that was asked can answer a call, and its error texts are shortened and stripped of control characters. Live work is recorded in `live_jobs` and audited when it starts. It ends with Core: a restart marks it failed, and every multi-step change leaves the old state usable until the new one is complete.
