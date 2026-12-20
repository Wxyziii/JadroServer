-- Only declarative metadata. A definition never grants filesystem access.
CREATE TABLE drive_network_shares (
    id TEXT PRIMARY KEY,
    workspace TEXT NOT NULL UNIQUE REFERENCES drive_managed_workspaces(id),
    name TEXT NOT NULL COLLATE NOCASE UNIQUE,
    read_only INTEGER NOT NULL CHECK (read_only IN (0,1)),
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0)
);
