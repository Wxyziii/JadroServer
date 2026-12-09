CREATE TABLE photo_change_heads (
    operator_id TEXT PRIMARY KEY REFERENCES operators(id) ON DELETE CASCADE,
    head INTEGER NOT NULL CHECK (head > 0)
) WITHOUT ROWID;

CREATE TABLE photo_change_events (
    operator_id TEXT NOT NULL REFERENCES photo_change_heads(operator_id) ON DELETE CASCADE,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('photo', 'album', 'reset')),
    target TEXT NOT NULL,
    PRIMARY KEY (operator_id, seq)
) WITHOUT ROWID;

CREATE INDEX photo_change_scope ON photo_change_events(operator_id, kind, seq);

-- Append inside the same transaction as the change, using a counter private to the account.
CREATE VIEW photo_change_append AS SELECT operator_id, kind, target FROM photo_change_events;

CREATE TRIGGER photo_change_append_event
INSTEAD OF INSERT ON photo_change_append
BEGIN
    INSERT INTO photo_change_heads(operator_id, head)
    SELECT NEW.operator_id, 1 WHERE EXISTS (SELECT 1 FROM operators WHERE id=NEW.operator_id)
    ON CONFLICT(operator_id) DO UPDATE SET head=head+1;

    INSERT INTO photo_change_events(operator_id, seq, kind, target)
    SELECT operator_id, head, NEW.kind, NEW.target FROM photo_change_heads
    WHERE operator_id=NEW.operator_id;

    DELETE FROM photo_change_events WHERE operator_id=NEW.operator_id
    AND seq <= (SELECT head-8192 FROM photo_change_heads WHERE operator_id=NEW.operator_id);
END;

CREATE TRIGGER photo_change_from_index_insert AFTER INSERT ON photo_index_items BEGIN
    INSERT INTO photo_change_append VALUES (NEW.operator_id, 'photo', NEW.id);
END;
CREATE TRIGGER photo_change_from_index_update AFTER UPDATE ON photo_index_items BEGIN
    INSERT INTO photo_change_append VALUES (NEW.operator_id, 'photo', NEW.id);
END;
CREATE TRIGGER photo_change_from_index_delete AFTER DELETE ON photo_index_items BEGIN
    INSERT INTO photo_change_append VALUES (OLD.operator_id, 'photo', OLD.id);
END;

CREATE TRIGGER photo_change_from_folders AFTER UPDATE OF revision ON photo_library_config BEGIN
    INSERT INTO photo_change_append VALUES (NEW.operator_id, 'reset', '');
END;
CREATE TRIGGER photo_change_from_availability AFTER UPDATE OF state ON photo_index_roots
WHEN OLD.state <> NEW.state BEGIN
    INSERT INTO photo_change_append VALUES (NEW.operator_id, 'reset', '');
END;

CREATE TRIGGER photo_change_from_favorite_insert AFTER INSERT ON photo_favorites BEGIN
    INSERT INTO photo_change_append VALUES (NEW.operator_id, 'photo', NEW.photo_id);
END;
CREATE TRIGGER photo_change_from_favorite_delete AFTER DELETE ON photo_favorites BEGIN
    INSERT INTO photo_change_append VALUES (OLD.operator_id, 'photo', OLD.photo_id);
END;

CREATE TRIGGER photo_change_from_album_insert AFTER INSERT ON photo_albums BEGIN
    INSERT INTO photo_change_append VALUES (NEW.operator_id, 'album', NEW.id);
END;
CREATE TRIGGER photo_change_from_album_rename AFTER UPDATE OF name ON photo_albums
WHEN OLD.name <> NEW.name BEGIN
    INSERT INTO photo_change_append VALUES (NEW.operator_id, 'album', NEW.id);
END;
CREATE TRIGGER photo_change_from_album_delete AFTER DELETE ON photo_albums BEGIN
    INSERT INTO photo_change_append VALUES (OLD.operator_id, 'album', OLD.id);
END;
CREATE TRIGGER photo_change_from_member_insert AFTER INSERT ON photo_album_items BEGIN
    INSERT INTO photo_change_append
    SELECT operator_id, 'album', id FROM photo_albums WHERE id=NEW.album_id;
END;
CREATE TRIGGER photo_change_from_member_delete AFTER DELETE ON photo_album_items BEGIN
    INSERT INTO photo_change_append
    SELECT operator_id, 'album', id FROM photo_albums WHERE id=OLD.album_id;
END;
