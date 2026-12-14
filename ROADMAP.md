# Development task board

For the owner priorities, family/mobile release sequence and deferred feature proposals, see [Future development roadmap](docs/future-roadmap.md). The engineering milestones below remain the existing task board.

| Milestone | Work | Acceptance |
| --- | --- | --- |
| 1. Vertical slice | TLS enrollment, machine grants, CPU/RAM/disk/network telemetry, durable diagnostic jobs, events, health and audit | Isolated smoke test |
| 2. Ubuntu staging | Exercise systemd and storage layout on a disposable Noble host, benchmark, restore Restic backup, add GPU, notifications, operator accounts and agent rotation | Repeatable test and restore receipts |
| Personal cloud identity | [Trusted device sessions](docs/identity-devices.md), household roles, scoped permissions, invitations and notification filtering | Device recovery and role isolation tested through direct API calls |
| 3. Drive | User-scoped storage, resumable upload, range downloads, search, previews, recycle, Samba and Syncthing | Boundary tests with concurrent file writers |
| 4. Workloads | Resource reservations and scoped Docker and Compose, registry updates, limits, networking, logs, health, backup and recovery | Clients operate assigned workloads only |
| 5. Games | Cross-host ARK transfers, SteamCMD and templates for Minecraft Java/Bedrock, Unturned, Rust, CS2, Terraria and Valheim | Restore and transfer test worlds across isolated hosts |
| 6. Admin and development | Authorized service, process, log, SMART, package, network, firewall, power and terminal jobs. Scoped GitHub, repo, dev container and build/deploy support | Least privilege and audit checks |
| 7. OpenRouter | Provider interface, model discovery, fail-closed free models, limits, usage and approved structured tool proposals | No paid fallback in free mode. Changes require authorized approval. |

Current status per feature, with evidence, is tracked in the JadroWorkspace roadmap
([ROADMAP.md](https://github.com/Wxyziii/JadroWorkspace/blob/main/ROADMAP.md), private).
