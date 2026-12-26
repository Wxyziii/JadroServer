-- Which game servers and ARK maps an account that isn't an administrator may see, or also start
-- and stop. No row means that it doesn't know about the server.
CREATE TABLE game_access (
    operator_id TEXT NOT NULL REFERENCES operators(id) ON DELETE CASCADE,
    game_id TEXT REFERENCES games(id) ON DELETE CASCADE,
    map_id TEXT REFERENCES ark_maps(id) ON DELETE CASCADE,
    access TEXT NOT NULL CHECK (access IN ('view','operate')),
    CHECK ((game_id IS NULL) <> (map_id IS NULL)),
    UNIQUE (operator_id, game_id),
    UNIQUE (operator_id, map_id)
);
