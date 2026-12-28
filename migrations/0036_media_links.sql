-- The Jellyfin account that Jadro made for an operator, for watching. Links that the host's
-- administrator keeps in JADRO_MEDIA_BINDINGS_FILE are not in here and come first.
CREATE TABLE media_links (
    operator_id TEXT PRIMARY KEY REFERENCES operators(id) ON DELETE CASCADE,
    jellyfin_user_id TEXT NOT NULL UNIQUE,
    token TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);
