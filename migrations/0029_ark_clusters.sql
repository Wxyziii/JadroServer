-- ARK: Survival Evolved. A cluster is maps that pass characters between them; each map runs on
-- one machine. Settings are JSON documents; what is queried has its own column.
CREATE TABLE ark_clusters (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    document TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE TABLE ark_maps (
    id TEXT PRIMARY KEY,
    cluster_id TEXT NOT NULL REFERENCES ark_clusters(id) ON DELETE CASCADE,
    machine_id TEXT NOT NULL REFERENCES machines(id),
    name TEXT NOT NULL,
    -- The first of four: game, raw socket and query over UDP, RCON over TCP on loopback.
    port INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    document TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE UNIQUE INDEX ark_maps_port ON ark_maps(machine_id, port);

-- The one copy of the game each machine keeps.
CREATE TABLE ark_machines (
    machine_id TEXT PRIMARY KEY REFERENCES machines(id),
    document TEXT NOT NULL
);

-- What players asked for in the game's chat, and what came of it.
CREATE TABLE ark_commands (
    id INTEGER PRIMARY KEY,
    cluster_id TEXT NOT NULL REFERENCES ark_clusters(id) ON DELETE CASCADE,
    time INTEGER NOT NULL DEFAULT (unixepoch()),
    player TEXT NOT NULL,
    text TEXT NOT NULL,
    outcome TEXT NOT NULL
);
CREATE INDEX ark_commands_cluster ON ark_commands(cluster_id, time);
