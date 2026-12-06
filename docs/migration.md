# Migration manifest

Measurements are estimates from the home-server audit. The current OS disk is a mechanical HDD. Refresh the inventory before migration and record backup snapshot IDs and exact restore locations privately.

| Scope | Audited estimate | Preservation and restore |
| --- | --- | --- |
| Fabric Minecraft | About 984 MB including the 289 MB world and 524 MB BlueMap cache | Quiesce and preserve world, settings, mods, players and server version. Verify with an isolated load. |
| Minecraft historical backup and mod staging | About 251 MB and 30 MB respectively | Restore an old world separately and compare its contents. |
| ARK saves and cluster data | About 34 GB for the tree | Cleanly stop all maps, preserve worlds, settings, mods, ownership and transfers. Verify transfer in both directions with restored maps. |
| ARK manager and bot | About 3.5 GB for manager tree including builds | Preserve source, app DB and configuration. Restore RCON and bot credentials from encrypted storage. |
| HomeOps and portal | HomeOps about 27 GB including about 20 GB workspace. Measure portal separately. | Preserve user files, configuration, source and transaction-consistent DB exports. Check database integrity after restore. |
| Redux | Total about 1.4 TB. Datasets about 15 GB. | Prioritize irreplaceable datasets, manifests and source. Select archives within available space. Protect signing keys separately. |
| Git and personal files | Measure at source | Record remotes, refs, submodules, LFS and worktree status. Bundle Git data and capture staged, unstaged and untracked project contents separately. Verify restored status. |
| Host configuration | Measure at source | Preserve active units, access policy, mount identifiers, share ACLs and required credentials through protected storage. |

Select irreplaceable subsets within the 2 TB USB capacity and allow for retention. Verify integrity, restore irreplaceable data into an isolated destination, compare checksums and open the restored databases and game saves. Keep the existing OS disk until those checks pass. Current restore status is unverified.
