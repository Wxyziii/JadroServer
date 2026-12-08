ALTER TABLE operators ADD COLUMN drive_enabled INTEGER NOT NULL DEFAULT 1
    CHECK (drive_enabled IN (0, 1));
