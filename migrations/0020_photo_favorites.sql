CREATE TABLE photo_favorites (
    operator_id TEXT NOT NULL REFERENCES operators(id) ON DELETE CASCADE,
    photo_id TEXT NOT NULL,
    PRIMARY KEY (operator_id, photo_id)
) WITHOUT ROWID;

CREATE INDEX photo_index_by_id ON photo_index_items(operator_id, id);
