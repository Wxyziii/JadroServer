-- Saved sets of ARK settings that can be put on any map.
CREATE TABLE ark_presets (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    document TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

-- How a cluster's shared files were when last the same on all its machines.
CREATE TABLE ark_agreements (
    cluster_id TEXT PRIMARY KEY REFERENCES ark_clusters(id) ON DELETE CASCADE,
    document TEXT NOT NULL
);
