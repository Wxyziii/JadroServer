CREATE TABLE drive_copy_jobs (
    id TEXT PRIMARY KEY NOT NULL,
    actor TEXT NOT NULL REFERENCES operators(id),
    source_volume TEXT NOT NULL,
    source_path TEXT NOT NULL,
    destination_volume TEXT NOT NULL,
    destination_path TEXT NOT NULL,
    state TEXT NOT NULL DEFAULT 'queued'
        CHECK(state IN ('queued','running','publishing','succeeded','failed','cancelled','interrupted')),
    bytes_copied INTEGER NOT NULL DEFAULT 0,
    total_bytes INTEGER,
    bytes_per_second INTEGER,
    sha256 TEXT,
    error_status INTEGER,
    cancel_requested INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX drive_copy_jobs_schedule ON drive_copy_jobs(state, created_at);
CREATE INDEX drive_copy_jobs_actor ON drive_copy_jobs(actor, created_at);
