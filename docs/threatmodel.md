# JadroServer threat model

Core exposes HTTPS and WSS to operators and gRPC to Agents. SQLite holds credential digests, operator assignments, job state, telemetry, notifications and audit history. This model covers the Phase 2A identity and monitoring foundation. Drive and Docker have additional boundaries documented with their experimental contracts.

| Boundary | Enforcement and residual risk |
| --- | --- |
| Operator to Core | Core hashes operator passwords with Argon2id and stores only session digests. Sessions have a 180-day lifetime and server-side logout. Machine access is checked against roles and assignments. The bootstrap bearer has full administrative authority and should stay in a root-managed private file. See Core authorization and src/operator.rs. |
| Browser to Core | The browser uses a Secure, HttpOnly, SameSite=Strict host cookie. Cookie-authenticated mutations and WebSocket upgrades require the configured HTTPS Origin, as does browser login. Keep untrusted content and apps on separate origins. See protect_browser. |
| Client connections | Per-listener connection slots and peer admission limits bound simultaneous transport work. The password hashing semaphore bounds memory use and the process-wide login budget constrains repeated guesses. A reverse proxy may aggregate users behind one peer address. Configure private reachability independently. See src/connection.rs. |
| Agent to Core | TLS validates the server name and CA. Enrollment binds an expiring token to a machine credential digest. Rotation immediately changes the accepted digest and revocation invalidates it. Agents can still report false data for their own machines. See enrolment, authenticate_agent and the credential endpoints. |
| Agent to host | The diagnostic path accepts typed actions. Linux sensors and service states are read-only. SMART privileges are confined to a separate optional local collector with a root-owned block-device allowlist. Agent receives only filtered snapshots without disk paths or serial numbers. |
| Core to backup | The scheduled backup verifies the selected mount and filesystem UUID and makes a consistent SQLite snapshot. Root controls the backup include list and password file. Preserve separate protected credential recovery material. |

A client that obtains a live bearer can exercise its granted operations until revocation or expiry. Audit records commit with security-sensitive operations and expire according to policy. They are mutable by Core or Linux root. Current operator management supports creation, scoped access and disabling. MFA, self-service recovery, off-host tamper-evident audit storage and hardware verification on the target server remain open.

## Live containers and games

| Boundary | Enforcement and residual risk |
| --- | --- |
| Core to Agent | The host opts in to each kind of work. Calls are typed and checked on both sides. Core can start containers on that daemon, so a compromised Core controls everything in it, but not the host: the daemon is rootless and the Agent refuses privileged options. |
| Agent to root | `jadro-helper` accepts only the Agent's user on a local socket, knows four typed operations and never runs a command it is sent. A file only root can write switches each on and names the services; one mistake in it, or other write access to it, switches everything off. Jadro, SSH, Docker, the network, systemd, services' and root's own processes are refused always. A compromised Core or Agent can therefore end containers' processes and act on the listed services, if those are switched on, and nothing else. The helper keeps its own record in the system's journal. |
| Browser or app to shell | The terminal is off until root enables `jadro-shell.socket`. Opening one needs an administrator's session and password; the ticket for it works once, for 30 seconds and for that sign-in. It runs as an expired account without rights, limited in memory, processes and time, and everything started in it ends with it. Opening, closing and refused passwords are audited, never what was typed |
| Process list and logs | Administrators only, and only from machines whose host switched it on. Command lines and logs can hold secrets; what looks like one is hidden, which is a help and no guarantee. |
| Administrator to containers | Every change and console is audited. Sessions are checked again every five seconds while a stream is open. |
| Compose files and modpacks | Read as hostile input. Compose files are normalized and checked, and only the result runs. Archives are checked for paths, links and size before anything is written. |
| Download sites | A fixed list of hosts over HTTPS, also after redirects. Files are compared with published hashes, which protects against damage and mirrors but not against a compromised site. |
| Game to network | Game containers have outbound access, including the local network. The CurseForge key is a file only Core can read, and is never returned. |
| Internet to game | Only servers an administrator opens through playit.gg, which sees and relays their traffic. They keep `online-mode` on and start with the whitelist on. playit's container joins only those servers' networks but, like every container, has outbound access: whoever controls the playit account could point a tunnel at another address the container reaches, so that account needs a strong password. |
