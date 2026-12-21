# Restoring from the nightly backup

The nightly Restic backup covers the paths in `JADRO_BACKUP_PATHS`, Jadro's database, and with `JADRO_BACKUP_GAME_VOLUMES` (the volumes folder of the rootless Docker) every Minecraft server's folder and backups and the ARK cluster folders. ARK worlds are archives in `JADRO_GAMES_ROOT/ark-backups`, which belongs in the path list.

Administrators look into snapshots and copy files or folders out of them through `/v1/backups/snapshots/{id}/files` and `/v1/backups/restores`. Core has no access to the repository: it leaves requests in `/var/lib/jadro-backup-requests/restore`, and `jadro-backup-restore.service` answers as root. It shows only what is below the folders in `/etc/jadro/restore-roots.txt`, so keys, tokens and the database can only be restored on the host. Browsing, copying and downloading are audited.

A copy never replaces anything. It is compared with the snapshot's own list (files and bytes), kept in `jadro-restored` on the backup disk for a week, and downloaded from there. An ARK world can be handed to a map with `POST /v1/games/ark/maps/{id}/backups/take` and restored from its Backups page.

Install the units, `/usr/local/libexec/jadro-backup-restore.py`, a drop-in with `ReadWritePaths=` for the backup disk, and set `JADRO_RESTORED_DIR` for Core. `scripts/test_backup_restore.py` tests the helper against a real repository (Linux, root, restic).
