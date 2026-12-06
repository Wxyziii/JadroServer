# JadroServer ownership

Claude Code owns the native frontend and JadroGlass integration. Codex owns Rust Core and Agent, migrations, deployment, backend testing, security and API contracts. Keep backend milestones in independent branches and worktrees. Changes to an API land with its OpenAPI, protobuf, WebSocket documentation and deterministic fixtures. Preserve existing clients and applied migrations.

Use isolated test systems and loopback listeners. Target Ubuntu 26.04 LTS, with Ubuntu 24.04 LTS maintained for compatibility. Keep secrets, site details and raw server audits in untracked local storage. Keep job actions typed and explicitly authorized.
