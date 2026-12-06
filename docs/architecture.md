# Architecture and decisions

Clients use HTTPS and WSS to reach Core. Agents dial Core over TLS gRPC. Core owns the database and queue. Agent collects inventory locally and maps a typed job action to a compiled implementation.

## ADR 1 · One Core, outbound Agent polling

Remote Linux and Windows Agents initiate their own connections. A poll submits telemetry and claims at most one job. Run workloads under independent supervisors when adding orchestration so they survive Core downtime.

## ADR 2 · SQLite WAL and leases

Core runs embedded SQLx migrations, enables WAL and foreign keys and sets a five-second busy timeout. Keep the database on local OS storage and use SQLite online backup for live copies. Machines and enrollment record identity and hashes. Grants record capabilities, scope and expiry. Samples use a monotonic ID and server timestamp. Defaults are 14 days of telemetry and five-minute cleanup. Jobs allow 100 pending entries per machine, one active lease and up to three attempts. Lease recovery happens when the Agent polls. Audit entries and job transitions commit together. Completed job and audit archival is pending.

## ADR 3 · Typed job boundary

The only job implementation reads system data using sysinfo. Job input carries no program or argument list. Disruptive jobs need action-specific idempotency and narrowly scoped privileges. HomeOps informed the planned temporary-upload, recycle and bounded-listing design. Its path-based resolver needs review before use with concurrent Samba and Syncthing writers. The archived portal and HomeOps informed migration and service layout.
