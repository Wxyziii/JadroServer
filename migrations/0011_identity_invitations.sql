CREATE TABLE identity_device_invitations (
    id TEXT PRIMARY KEY NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    issuer_session_hash TEXT NOT NULL REFERENCES sessions(token_hash) ON DELETE CASCADE,
    operator_id TEXT NOT NULL REFERENCES operators(id) ON DELETE CASCADE,
    device_name TEXT NOT NULL,
    expires_at INTEGER NOT NULL
);
CREATE INDEX identity_device_invitations_expiry ON identity_device_invitations(expires_at);
CREATE INDEX identity_device_invitations_issuer ON identity_device_invitations(issuer_session_hash);
CREATE INDEX identity_device_invitations_operator ON identity_device_invitations(operator_id, expires_at);
