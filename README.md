# JadroServer

Rust backend for home-server management. The first vertical slice uses Axum HTTPS and WebSockets, Tonic gRPC with rustls, and SQLx with SQLite WAL. Core manages credentials, inventory, telemetry, the queue and audit history. Agent collects CPU, RAM, disk and network data and runs a built-in system diagnostic.

The backend is a Cargo workspace with two executables, jadro-core and jadro-agent, and root-level packages for identity, Drive, containers, backup, monitoring, networking, database, protocol and shared utilities. See [backend packages](docs/architecture.md#backend-packages) for the folder map.

Run `cargo build --locked --release` then `python scripts/smoke.py` with OpenSSL available. The smoke test runs both binaries on loopback with temporary credentials and a temporary database.

- [Architecture and database](docs/architecture.md)
- [REST contract](docs/openapi.json) and [gRPC contract](proto/agent.proto)
- [Frontend integration](docs/frontend.md)
- Game servers: [Minecraft](docs/minecraft.md#servers-made-from-the-app), [ARK](docs/ark.md), [Valheim](docs/valheim.md), [Project Zomboid](docs/zomboid.md), [Terraria](docs/terraria.md) and [Unturned](docs/unturned.md)
- [Processes, services and the helper](docs/system.md)
- [Scheduled tasks](docs/tasks.md) and [automation](docs/automation.md)
- [Ubuntu deployment](docs/deployment.md) and [migration](docs/migration.md)
- [Threat model](docs/threatmodel.md)
- [Testing](docs/testing.md)
- [Roadmap and task board](ROADMAP.md)
