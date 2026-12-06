CREATE TABLE machines (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    platform TEXT NOT NULL,
    cpu_model TEXT NOT NULL,
    logical_cores INTEGER NOT NULL,
    memory_bytes INTEGER NOT NULL,
    credential_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    last_seen INTEGER
);
CREATE TABLE enrollment (
    token_hash TEXT PRIMARY KEY NOT NULL,
    expires_at INTEGER NOT NULL,
    machine_id TEXT REFERENCES machines(id)
);
CREATE TABLE grants (
    token_hash TEXT PRIMARY KEY NOT NULL,
    machine_id TEXT NOT NULL REFERENCES machines(id),
    capability TEXT NOT NULL CHECK (capability IN ('monitor', 'diagnostics')),
    expires_at INTEGER NOT NULL
);
CREATE TABLE samples (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    machine_id TEXT NOT NULL REFERENCES machines(id),
    recorded_at INTEGER NOT NULL DEFAULT (unixepoch()),
    payload TEXT NOT NULL
);
CREATE INDEX samples_machine_time ON samples(machine_id, id DESC);
CREATE INDEX samples_retention ON samples(recorded_at);
CREATE TABLE jobs (
    id TEXT PRIMARY KEY NOT NULL,
    machine_id TEXT NOT NULL REFERENCES machines(id),
    action TEXT NOT NULL CHECK(action = 'system-summary'),
    state TEXT NOT NULL CHECK(state IN ('queued','running','succeeded','failed')),
    attempts INTEGER NOT NULL DEFAULT 0,
    lease_id TEXT,
    lease_until INTEGER,
    output TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX jobs_machine_queue ON jobs(machine_id, state, created_at);
CREATE TABLE audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL DEFAULT (unixepoch()),
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL
);
