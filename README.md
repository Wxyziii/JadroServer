# JadroServer

Rust backend for home-server management. The first vertical slice uses Axum HTTPS and WebSockets, Tonic gRPC with rustls, and SQLx with SQLite WAL. Core manages credentials, inventory, telemetry, the queue and audit history. Agent collects CPU, RAM, disk and network data and runs a built-in system diagnostic.

Run `cargo build --locked --release` then `python scripts/smoke.py` with OpenSSL available. The smoke test runs both binaries on loopback with temporary credentials and a temporary database.

- [Architecture and database](docs/architecture.md)
- [REST contract](docs/openapi.json) and [gRPC contract](proto/agent.proto)
- [Frontend integration](docs/frontend.md)
- [Ubuntu deployment](docs/deployment.md) and [migration](docs/migration.md)
- [Threat model](docs/threatmodel.md)
- [Testing](docs/testing.md)
- [Roadmap and task board](ROADMAP.md)
