CREATE TABLE identity_devices (
    id TEXT PRIMARY KEY,
    operator_id TEXT NOT NULL REFERENCES operators(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    refresh_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    last_used_at INTEGER NOT NULL DEFAULT (unixepoch()),
    expires_at INTEGER NOT NULL
);
CREATE INDEX identity_devices_operator ON identity_devices(operator_id, expires_at);
CREATE INDEX identity_devices_expiration ON identity_devices(expires_at);

CREATE TABLE identity_spent_refresh (
    token_hash TEXT PRIMARY KEY,
    device_id TEXT NOT NULL REFERENCES identity_devices(id) ON DELETE CASCADE
);
CREATE INDEX identity_spent_refresh_device ON identity_spent_refresh(device_id);

ALTER TABLE sessions ADD COLUMN device_id TEXT REFERENCES identity_devices(id) ON DELETE CASCADE;
CREATE INDEX sessions_device ON sessions(device_id);
