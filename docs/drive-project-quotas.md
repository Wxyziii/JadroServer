# Drive kernel quota staging and production migration

The disposable runner creates an ext4 filesystem inside a new regular file. It assigns distinct project IDs to two inherited directory trees and gives each project a hard block and inode limit. Separate unprivileged UIDs write into the same project to measure aggregate enforcement. The second project has an independent budget. The test also checks cross-project rename and link rejection, space reclamation, and sparse-file accounting.

Project quotas account for allocated blocks and inodes. The existing REST quota includes logical file lengths and reservations for staged uploads. These are different checks. A sparse file can have a large logical size with small allocation, so kernel enforcement alone cannot reproduce the REST quota for external writers. Keep the REST reservation checks. Before enabling writable Samba or Syncthing, establish an approved common accounting policy and test operations that create holes, truncate, rename, or bring existing files into a workspace.

## Production preparation

1. Capture filesystem UUIDs, volume registry, ACLs, project IDs, free space, workspace usage and service configuration. Verify a recoverable backup on an independent failure domain. Keep the existing backup and Drive USB partitions accounted as one physical disk.
2. Use an approved spare filesystem to rehearse migration. Create project boundaries for private and shared workspaces, including their files, staging and trash directories. Give one ID to the whole workspace so publishing and recycling stay within the same project. Verify ID inheritance for new and imported paths and check existing links and ownership.
3. Verify REST reservations, shared writes and background transfer behavior. Exercise real Samba and Syncthing writers together with REST and verify limits, identity separation, interrupted transfers, conflicts, sparse files and failure on a missing or incorrect mount. Keep protocols read-only until these checks pass.
4. Obtain explicit approval for any production filesystem, mount or disk change. If approved, close write ingress, allow active operations to finish, take a protected rollback snapshot, and copy and verify data on the replacement before switching the registry to the verified UUID. Leave the source intact through acceptance.
5. For rollback, close write ingress, reconcile any writes accepted on the candidate, then restore the prior registry and mount binding. Keep the previous data and configuration until rollback is no longer needed. Verify readiness, authorization and a representative read from each volume before reopening access.

The preferred rehearsal is copy-and-cutover on separately approved storage. No production filesystem feature change is part of this change.

## Accounting decision for network writers

Keep the logical workspace limit, including unfilled upload reservations,
as the primary limit. Enforce independent hard limits on project blocks and
inodes as a second check. Neither limit can compensate for exhaustion of the
other. Report filesystem quota exhaustion as HTTP 507. An upload record with
missing staged data retains its full reservation until reconciled.

The staging runner executes the Drive accounting test under an unprivileged UID
inside an inherited ext4 project. It checks an outstanding reservation, a sparse
file over the logical limit and an allocation below the logical limit that fails
at the kernel limit. This verifies the two checks in Drive. Samba still needs a
synchronous admission check serialized with Drive mutations and reservations,
including truncate, sparse extension, copy and rename operations. Keep production
exports read-only until this is implemented and verified.
