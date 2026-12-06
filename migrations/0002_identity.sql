CREATE TABLE operators (
    id TEXT PRIMARY KEY NOT NULL,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('admin','member')),
    disabled_at INTEGER
);
CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY NOT NULL,
    operator_id TEXT NOT NULL REFERENCES operators(id) ON DELETE CASCADE,
    expires_at INTEGER NOT NULL
);
CREATE INDEX sessions_expiry ON sessions(expires_at);
CREATE TABLE operator_machines (
    operator_id TEXT NOT NULL REFERENCES operators(id) ON DELETE CASCADE,
    machine_id TEXT NOT NULL REFERENCES machines(id),
    capability TEXT NOT NULL CHECK (capability IN ('monitor','diagnostics')),
    PRIMARY KEY (operator_id, machine_id)
);
CREATE INDEX audit_retention ON audit(at);
ALTER TABLE machines ADD COLUMN revoked_at INTEGER;
