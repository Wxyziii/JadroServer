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
| JadroContainers | Typed workload contract and Docker execution |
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
