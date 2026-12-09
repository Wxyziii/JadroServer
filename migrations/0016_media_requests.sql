CREATE TABLE media_requests (
    id TEXT PRIMARY KEY,
    operator_id TEXT NOT NULL REFERENCES operators(id),
    kind TEXT NOT NULL CHECK (kind IN ('movie', 'series')),
    title TEXT NOT NULL,
    year INTEGER CHECK (year BETWEEN 1888 AND 2200),
    status TEXT NOT NULL CHECK (status IN ('pending', 'approved', 'declined', 'available')),
    reason TEXT,
    created_at INTEGER NOT NULL DEFAULT (unixepoch()),
    updated_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE INDEX media_requests_operator ON media_requests(operator_id, created_at DESC, id);
CREATE UNIQUE INDEX media_requests_active ON media_requests(operator_id, kind, title COLLATE NOCASE, coalesce(year, 0))
    WHERE status IN ('pending', 'approved');

CREATE TABLE media_request_approvers (
    operator_id TEXT PRIMARY KEY REFERENCES operators(id)
);

CREATE TABLE media_request_notifications (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    operator_id TEXT NOT NULL REFERENCES operators(id),
    request_id TEXT NOT NULL UNIQUE REFERENCES media_requests(id),
    recorded_at INTEGER NOT NULL DEFAULT (unixepoch())
);

CREATE INDEX media_request_notifications_operator ON media_request_notifications(operator_id, id);
