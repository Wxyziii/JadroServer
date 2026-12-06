# JadroServer threat model

Core exposes HTTPS and WSS to operators and gRPC to Agents. SQLite holds credential digests, operator assignments, job state, telemetry, notifications and audit history. This model covers the Phase 2A identity and monitoring foundation. Drive and Docker have additional boundaries documented with their experimental contracts.

| Boundary | Enforcement and residual risk |
| --- | --- |
| Operator to Core | Core hashes operator passwords with Argon2id and stores only session digests. Sessions have an eight-hour lifetime and server-side logout. Machine access is checked against roles and assignments. The bootstrap bearer has full administrative authority and should stay in a root-managed private file. See Core authorization and src/operator.rs. |
| Browser to Core | The browser uses a Secure, HttpOnly, SameSite=Strict host cookie. Cookie-authenticated mutations and WebSocket upgrades require the configured HTTPS Origin, as does browser login. Keep untrusted content and apps on separate origins. See protect_browser. |
| Client connections | Per-listener connection slots and peer admission limits bound simultaneous transport work. The password hashing semaphore bounds memory use and the process-wide login budget constrains repeated guesses. A reverse proxy may aggregate users behind one peer address. Configure private reachability independently. See src/connection.rs. |
| Agent to Core | TLS validates the server name and CA. Enrollment binds an expiring token to a machine credential digest. Rotation immediately changes the accepted digest and revocation invalidates it. Agents can still report false data for their own machines. See enrolment, authenticate_agent and the credential endpoints. |
| Agent to host | The diagnostic path accepts typed actions. Linux sensors and service states are read-only. SMART privileges are confined to a separate optional local collector with a root-owned block-device allowlist. Agent receives only filtered snapshots without disk paths or serial numbers. |
| Core to backup | The scheduled backup verifies the selected mount and filesystem UUID and makes a consistent SQLite snapshot. Root controls the backup include list and password file. Preserve separate protected credential recovery material. |

A client that obtains a live bearer can exercise its granted operations until revocation or expiry. Audit records commit with security-sensitive operations and expire according to policy. They are mutable by Core or Linux root. Current operator management supports creation, scoped access and disabling. MFA, self-service recovery, off-host tamper-evident audit storage and hardware verification on the target server remain open.
