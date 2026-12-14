# JadroServer ownership

Claude Code owns the native frontend and JadroGlass integration. Codex owns Rust Core and Agent, migrations, deployment, backend testing, security and API contracts. Keep backend milestones in independent branches and worktrees. Changes to an API land with its OpenAPI, protobuf, WebSocket documentation and deterministic fixtures. Preserve existing clients and applied migrations.

Use isolated test systems and loopback listeners. Target Ubuntu 26.04 LTS, with Ubuntu 24.04 LTS maintained for compatibility. Keep secrets, site details and raw server audits in untracked local storage. Keep job actions typed and explicitly authorized.

## Backend workspace

Keep the PascalCase package directories listed in [the architecture guide](docs/architecture.md#backend-packages). Keep Rust package names in kebab-case and coordinate dependency versions and the lockfile at the root. Core composes server features. Agent composes monitoring and machine-local execution. Feature packages expose narrow documented APIs and depend on shared contracts or infrastructure in one direction. Add a package when it owns implemented functionality with a cohesive interface and independent tests. Keep deployment at two processes unless there is a demonstrated operational requirement.

Use portable defaults and isolate operating-system adapters. Enforce operator and machine scope at the owning feature boundary. Keep protocol definitions and migration files at their canonical root paths. Run `cargo fmt --all -- --check`, `cargo clippy --workspace --locked --all-targets -- -D warnings` and `cargo test --workspace --locked`. Follow [staging and smoke tests](docs/testing.md) and the [deployment guide](docs/deployment.md) for release builds, install and rollback.

## Ecosystem coordination

Cross-repository status, the evidence-based roadmap, agent handoffs, skills and a read-only status
MCP server live in the private [JadroWorkspace](https://github.com/Wxyziii/JadroWorkspace) repository. Check its feature matrix and
handoffs before starting a milestone; record client-facing contract changes there after merge.
This file stays authoritative for JadroServer code. Agents prepare production deployments; the
owner authorizes and runs them. Merging follows the JadroWorkspace
[merge policy](https://github.com/Wxyziii/JadroWorkspace/blob/main/docs/development/merge-policy.md): `./jadro pr merge` checks CI, reviews, conflicts, concurrent work and risk;
security-sensitive changes need the other agent's review, critical ones the owner. A merge is not a deployment.
