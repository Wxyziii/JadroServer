-- Rules that react to what happens, and what became of each time.
CREATE TABLE rules (
    id TEXT PRIMARY KEY,
    revision INTEGER NOT NULL DEFAULT 1,
    name TEXT NOT NULL,
    enabled INTEGER NOT NULL,
    -- When, if and then, as the API has them.
    document TEXT NOT NULL,
    failures INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE TABLE rule_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    rule_id TEXT NOT NULL REFERENCES rules(id) ON DELETE CASCADE,
    at INTEGER NOT NULL DEFAULT (unixepoch()),
    finished_at INTEGER,
    -- What it was about, and what happened to it, in words.
    subject TEXT NOT NULL,
    happened TEXT NOT NULL,
    machine_id TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL,
    target_name TEXT NOT NULL,
    input TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('waiting','running','succeeded','failed','skipped','declined','expired')),
    message TEXT,
    -- Who approved or declined it.
    actor TEXT
);
CREATE INDEX rule_runs_rule ON rule_runs(rule_id, id);
-- One rule never does the same thing twice at once.
CREATE UNIQUE INDEX rule_runs_one ON rule_runs(rule_id, action, target) WHERE state IN ('waiting','running');
