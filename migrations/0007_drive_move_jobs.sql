ALTER TABLE drive_copy_jobs ADD COLUMN operation TEXT NOT NULL DEFAULT 'copy'
    CHECK(operation IN ('copy','move'));
ALTER TABLE drive_copy_jobs ADD COLUMN source_recycle_id TEXT;
