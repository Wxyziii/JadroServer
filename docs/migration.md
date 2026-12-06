# Migration procedure

Keep the source manifest and site-specific inventory outside Git. Record source locations, sizes, snapshot IDs, Git status, prerequisite credentials by reference, restore dependencies and verification records in the private manifest.

| Data | Preservation | Restore verification |
| --- | --- | --- |
| Game worlds and cluster transfers | Quiesce writers. Capture matched saves, mods, versions, settings and transfer directories. | Open disposable worlds and verify player and transfer state. |
| Applications and SQLite databases | Use supported online backups or stop application writers. Keep persistent configuration and service identities. | Open databases, compare records and run integrity checks. |
| Repositories and personal files | Capture refs, staged and unstaged changes, relevant untracked files, LFS and submodule state. | Compare Git status and selected content checksums. |
| Host configuration | Preserve required mounts, units, access policy, share settings and credentials through protected storage. | Reapply intended access and verify from approved clients. |

Select irreplaceable data within the capacity of the backup media and reserve room for retention. Restore into an isolated target, verify checksums and open the restored databases and saves before considering removal of the original OS disk.
