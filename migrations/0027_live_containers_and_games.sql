-- What the host administrator enabled for live calls, as the Agent last reported it.
ALTER TABLE machines ADD COLUMN live TEXT;

CREATE TABLE live_jobs (
    id TEXT PRIMARY KEY,
    machine_id TEXT NOT NULL REFERENCES machines(id) ON DELETE CASCADE,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    target TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('running','succeeded','failed')),
    output TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);
CREATE INDEX live_jobs_machine ON live_jobs(machine_id, created_at);

CREATE TABLE docker_projects (
    machine_id TEXT NOT NULL REFERENCES machines(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    compose TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    updated_at INTEGER NOT NULL DEFAULT (unixepoch()),
    PRIMARY KEY (machine_id, name)
);

-- The settings of a game server are one JSON document; what is queried has its own column.
CREATE TABLE games (
    id TEXT PRIMARY KEY,
    machine_id TEXT NOT NULL REFERENCES machines(id),
    name TEXT NOT NULL,
    port INTEGER NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1,
    document TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    removed_at INTEGER
);
CREATE UNIQUE INDEX games_port ON games(machine_id, port) WHERE removed_at IS NULL;

CREATE TABLE game_addons (
    id TEXT PRIMARY KEY,
    game_id TEXT NOT NULL REFERENCES games(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    document TEXT NOT NULL,
    UNIQUE (game_id, path)
);

CREATE TABLE game_backups (
    id TEXT PRIMARY KEY,
    game_id TEXT NOT NULL REFERENCES games(id) ON DELETE CASCADE,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    size_bytes INTEGER NOT NULL,
    reason TEXT NOT NULL,
    document TEXT NOT NULL
);
CREATE INDEX game_backups_game ON game_backups(game_id, created_at);

CREATE TABLE game_samples (
    game_id TEXT NOT NULL REFERENCES games(id) ON DELETE CASCADE,
    time INTEGER NOT NULL,
    players_online INTEGER,
    cpu_percent REAL,
    memory_bytes INTEGER,
    PRIMARY KEY (game_id, time)
) WITHOUT ROWID;
