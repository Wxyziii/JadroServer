-- What people have scheduled, and how each run went.
CREATE TABLE tasks (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL DEFAULT 1,
    name TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL,
    -- As it was called when the task was saved, for a target that is gone or out of reach.
    target_name TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    input TEXT NOT NULL,
    cron TEXT NOT NULL,
    time_zone TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    catch_up INTEGER NOT NULL,
    next_at INTEGER,
    failures INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX tasks_due ON tasks(next_at) WHERE enabled=1;
CREATE TABLE task_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL REFERENCES tasks(id) ON DELETE CASCADE,
    actor TEXT NOT NULL,
    planned_at INTEGER,
    started_at INTEGER NOT NULL DEFAULT (unixepoch()),
    finished_at INTEGER,
    state TEXT NOT NULL CHECK (state IN ('running','succeeded','failed','skipped')),
    message TEXT
);
CREATE INDEX task_runs_task ON task_runs(task_id, id);
-- A task never runs twice at once.
CREATE UNIQUE INDEX task_runs_one ON task_runs(task_id) WHERE state='running';
