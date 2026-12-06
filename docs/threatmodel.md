# JadroServer threat model

Core exposes TLS REST and WebSockets to operators and TLS gRPC to Agents. SQLite holds the machine registry, normalized telemetry, queue state, authorization digests and operation history. Agent reports local system data and recognizes one read-only action. This model covers the first vertical slice.

| Boundary | Enforcement and protected assets |
| --- | --- |
| Operator to Core | TLS is required. Core checks the bootstrap bearer separately from scoped, expiring machine grants. A monitor reads and a diagnostics grant also queues the allowlisted action. WebSockets use the same authorization for connection, periodic checks and delivery. See `Core::authorize`, `queue` and `events` in `src/bin/jadro-core.rs`. |
| Agent to Core | The Agent verifies the configured CA and server name. Enrollment binds an expiring token to one machine credential digest in one transaction. Subsequent calls resolve the identity from the bearer digest. Job completion requires machine ownership and the current lease. See `enroll`, `authenticate_agent`, `poll` and `complete` in the Core. |
| Job to Agent | The Agent dispatches a compiled read-only system summary using sysinfo. It accepts neither executable paths nor shell arguments. See `diagnostic` in `src/bin/jadro-agent.rs`. |
| Services to host | Separate Linux service accounts, restricted filesystem writes and empty capability bounding sets protect host resources. Root configures secret files with group read access for the intended service only. See `deploy/jadro-core.service`, `deploy/jadro-agent.service` and `deploy/install.sh`. |
| Host to backup | The privileged scheduled task validates a configured mount and UUID, snapshots the WAL database with SQLite's online backup API and writes an encrypted Restic repository. The root-controlled allowlist and secret are trusted inputs. See `deploy/backup.sh`. |

A client with a stolen bearer can exercise that credential's privileges until expiry or rotation. A compromised Agent can falsify its own samples and job reports. Treat telemetry as untrusted data. A compromised Core or Linux root can edit SQLite history, change binaries and retrieve local secrets. Audit logs are useful for operations and lack independent tamper protection.

Keep the listeners on approved private networks. Request size, retention and per-machine pending jobs have bounds. Connection-level rate limits, agent credential rotation and revocation, operator accounts, cross-origin browser authentication and off-host audit storage remain production gates. The current service identity model uses bearer tokens over server-authenticated TLS. Backup media, DNS, CA distribution and network policy require separate deployment validation.
