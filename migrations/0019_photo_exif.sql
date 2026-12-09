ALTER TABLE photo_index_items ADD COLUMN taken INTEGER;
ALTER TABLE photo_index_items ADD COLUMN capture_metadata TEXT;
ALTER TABLE photo_index_items ADD COLUMN metadata_version INTEGER NOT NULL DEFAULT 0;
CREATE INDEX photo_index_capture_order ON photo_index_items(operator_id, coalesce(taken, modified) DESC, id DESC);
