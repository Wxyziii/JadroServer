CREATE TABLE photo_library_config (
    operator_id TEXT PRIMARY KEY REFERENCES operators(id) ON DELETE CASCADE,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0)
);

CREATE TABLE photo_library_folders (
    operator_id TEXT NOT NULL REFERENCES photo_library_config(operator_id) ON DELETE CASCADE,
    volume TEXT NOT NULL,
    path TEXT NOT NULL,
    PRIMARY KEY (operator_id, volume, path)
);
