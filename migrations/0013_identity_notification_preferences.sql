CREATE TABLE identity_notification_preferences (
    operator_id TEXT PRIMARY KEY NOT NULL REFERENCES operators(id) ON DELETE CASCADE,
    infrastructure_enabled INTEGER NOT NULL CHECK (infrastructure_enabled IN (0,1))
);
