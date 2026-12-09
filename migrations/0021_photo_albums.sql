CREATE TABLE photo_albums (
    id TEXT PRIMARY KEY NOT NULL,
    operator_id TEXT NOT NULL REFERENCES operators(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    created_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE INDEX photo_albums_owner ON photo_albums(operator_id, name, id);

CREATE TABLE photo_album_items (
    album_id TEXT NOT NULL REFERENCES photo_albums(id) ON DELETE CASCADE,
    photo_id TEXT NOT NULL,
    PRIMARY KEY (album_id, photo_id)
) WITHOUT ROWID;
