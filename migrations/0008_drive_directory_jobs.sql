ALTER TABLE drive_copy_jobs ADD COLUMN kind TEXT NOT NULL DEFAULT 'file'
    CHECK(kind IN ('file','directory'));
