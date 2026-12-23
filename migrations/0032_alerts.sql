-- Alerts about backups and disks. The kinds are named in the code, so a new one needs no new table.
CREATE TABLE notifications_v3 (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    machine_id TEXT NOT NULL REFERENCES machines(id),
    kind TEXT NOT NULL CHECK (length(kind) <= 32 AND kind GLOB '[a-z]*.[a-z]*'),
    target TEXT NOT NULL,
    recorded_at INTEGER NOT NULL DEFAULT (unixepoch())
);
INSERT INTO notifications_v3(id,machine_id,kind,target,recorded_at)
    SELECT id,machine_id,kind,target,recorded_at FROM notifications;
INSERT INTO sqlite_sequence(name,seq)
    SELECT 'notifications_v3',seq FROM sqlite_sequence WHERE name='notifications'
    AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name='notifications_v3');
UPDATE sqlite_sequence SET seq=MAX(seq,COALESCE((SELECT seq FROM sqlite_sequence WHERE name='notifications'),0))
    WHERE name='notifications_v3';
DROP TABLE notifications;
ALTER TABLE notifications_v3 RENAME TO notifications;
CREATE INDEX notifications_machine_cursor ON notifications(machine_id,id);
CREATE INDEX notifications_retention ON notifications(recorded_at);

-- What was last said about a disk or a backup, so each problem is reported once.
CREATE TABLE alert_states (
    machine_id TEXT NOT NULL REFERENCES machines(id) ON DELETE CASCADE,
    subject TEXT NOT NULL,
    state TEXT NOT NULL,
    PRIMARY KEY(machine_id,subject)
);
