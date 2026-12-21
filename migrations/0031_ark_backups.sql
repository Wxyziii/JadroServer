-- Copies of ARK worlds, kept beside Core whichever machine runs the map. A backup outlives its map:
-- a new map of the same kind in the cluster can take it over, also on another machine.
CREATE TABLE ark_backups (
    id TEXT PRIMARY KEY,
    map_id TEXT NOT NULL,
    cluster_id TEXT NOT NULL,
    map TEXT NOT NULL,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    size_bytes INTEGER NOT NULL,
    sha512 TEXT NOT NULL,
    reason TEXT NOT NULL
);
CREATE INDEX ark_backups_map ON ark_backups(map_id, created_at);
CREATE INDEX ark_backups_kind ON ark_backups(cluster_id, map, created_at);
