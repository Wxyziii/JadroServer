CREATE TABLE photo_index_roots (
    operator_id TEXT NOT NULL,
    volume TEXT NOT NULL,
    root TEXT NOT NULL,
    revision INTEGER NOT NULL,
    scanned_at INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('ready', 'unavailable', 'too_large')),
    PRIMARY KEY (operator_id, volume, root),
    FOREIGN KEY (operator_id, volume, root) REFERENCES photo_library_folders(operator_id, volume, path) ON DELETE CASCADE
);

CREATE TABLE photo_index_items (
    operator_id TEXT NOT NULL,
    volume TEXT NOT NULL,
    root TEXT NOT NULL,
    id TEXT NOT NULL,
    path TEXT NOT NULL,
    size INTEGER NOT NULL,
    modified INTEGER NOT NULL,
    modified_nanos INTEGER NOT NULL,
    width INTEGER NOT NULL,
    height INTEGER NOT NULL,
    PRIMARY KEY (operator_id, volume, root, path),
    FOREIGN KEY (operator_id, volume, root) REFERENCES photo_index_roots(operator_id, volume, root) ON DELETE CASCADE
);

CREATE INDEX photo_index_chronological ON photo_index_items(operator_id, modified DESC, id DESC);
