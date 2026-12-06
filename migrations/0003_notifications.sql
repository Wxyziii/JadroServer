ALTER TABLE machines ADD COLUMN offline_at INTEGER;

CREATE TABLE notifications (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    machine_id TEXT NOT NULL REFERENCES machines(id),
    kind TEXT NOT NULL CHECK (kind IN ('machine.offline','machine.online','job.failed')),
    target TEXT NOT NULL,
    recorded_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX notifications_machine_cursor ON notifications(machine_id,id);
CREATE INDEX notifications_retention ON notifications(recorded_at);
