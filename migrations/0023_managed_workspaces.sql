CREATE TABLE drive_managed_workspaces (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    volume TEXT NOT NULL,
    owner TEXT NOT NULL REFERENCES operators(id),
    quota_bytes INTEGER NOT NULL CHECK (quota_bytes > 0),
    revision INTEGER NOT NULL DEFAULT 1,
    archived_at INTEGER
);

CREATE TABLE drive_managed_workspace_acl (
    workspace TEXT NOT NULL REFERENCES drive_managed_workspaces(id),
    kind TEXT NOT NULL CHECK (kind IN ('user','group')),
    principal TEXT NOT NULL,
    access INTEGER NOT NULL CHECK (access IN (1,2)),
    PRIMARY KEY (workspace,kind,principal)
) WITHOUT ROWID;

CREATE INDEX drive_managed_workspace_acl_principal ON drive_managed_workspace_acl(kind,principal,workspace);
