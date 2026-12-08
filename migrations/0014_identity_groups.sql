CREATE TABLE identity_groups (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE
);
CREATE TABLE identity_group_members (
    group_id TEXT NOT NULL REFERENCES identity_groups(id) ON DELETE CASCADE,
    operator_id TEXT NOT NULL REFERENCES operators(id) ON DELETE CASCADE,
    PRIMARY KEY (group_id, operator_id)
);
CREATE INDEX identity_groups_by_operator ON identity_group_members(operator_id, group_id);
