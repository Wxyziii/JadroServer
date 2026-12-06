CREATE TABLE service_status (
    machine_id TEXT NOT NULL REFERENCES machines(id),
    unit TEXT NOT NULL,
    state TEXT NOT NULL,
    last_seen INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY(machine_id,unit)
);

CREATE TABLE notifications_v2 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    machine_id TEXT NOT NULL REFERENCES machines(id),
    kind TEXT NOT NULL CHECK (kind IN ('machine.offline','machine.online','job.failed','service.failed')),
    target TEXT NOT NULL,
    recorded_at INTEGER NOT NULL DEFAULT (unixepoch())
);
INSERT INTO notifications_v2(id,machine_id,kind,target,recorded_at)
    SELECT id,machine_id,kind,target,recorded_at FROM notifications;
INSERT INTO sqlite_sequence(name,seq)
    SELECT 'notifications_v2',seq FROM sqlite_sequence WHERE name='notifications'
    AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name='notifications_v2');
UPDATE sqlite_sequence SET seq=MAX(seq,COALESCE((SELECT seq FROM sqlite_sequence WHERE name='notifications'),0))
    WHERE name='notifications_v2';
DROP TABLE notifications;
ALTER TABLE notifications_v2 RENAME TO notifications;
CREATE INDEX notifications_machine_cursor ON notifications(machine_id,id);
CREATE INDEX notifications_retention ON notifications(recorded_at);
