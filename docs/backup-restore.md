# Restoring from the nightly backup

The nightly Restic backup covers the paths in `JADRO_BACKUP_PATHS`, Jadro's database, and with `JADRO_BACKUP_GAME_VOLUMES` (the volumes folder of the rootless Docker) every Minecraft server's folder and backups and the ARK cluster folders. ARK worlds are archives in `JADRO_GAMES_ROOT/ark-backups`, which belongs in the path list.

Administrators look into snapshots and copy files or folders out of them through `/v1/backups/snapshots/{id}/files` and `/v1/backups/restores`. Core has no access to the repository: it leaves requests in `/var/lib/jadro-backup-requests/restore`, and `jadro-backup-restore.service` answers as root. It shows only what is below the folders in `/etc/jadro/restore-roots.txt`, so keys, tokens and the database can only be restored on the host. Browsing, copying and downloading are audited.

A copy never replaces anything. It is compared with the snapshot's own list (files and bytes), kept in `jadro-restored` on the backup disk for a week, and downloaded from there. An ARK world can be handed to a map with `POST /v1/games/ark/maps/{id}/backups/take` and restored from its Backups page.

Install the units, `/usr/local/libexec/jadro-backup-restore.py`, a drop-in with `ReadWritePaths=` for the backup disk, and set `JADRO_RESTORED_DIR` for Core. `scripts/test_backup_restore.py` tests the helper against a real repository (Linux, root, restic).

## Drive disks

`JADRO_BACKUP_DISKS` in `/etc/jadro/backup.env` lists disks to save whole, separated by colons (`/srv/storage:/srv/other`). A disk that isn't mounted fails the run in the phase `drive`; everything else is still saved, and no older snapshot is removed.

## A copy outside the home

`provision-offsite.sh` sets up a second repository in any S3-compatible storage. It asks for the keys on the server and prints the repository address and password to keep outside the home. After every successful backup, `jadro-backup-offsite.service` copies the newest snapshot there, tidies up and checks the copy. `JADRO_OFFSITE_UPLOAD_KIB` limits its upload speed, and `JADRO_OFFSITE_KEEP_DAILY`, `_WEEKLY` and `_MONTHLY` set how much it keeps. `GET /v1/backups/offsite` shows the last run.

To restore on a new machine: `restic -r <repository> restore latest --target <folder>` with the storage keys in `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`.

## Alerts

Core reports a failed or overdue backup or off-site copy, a disk with little room left, and a disk that fails its own check or finds new errors. Each problem is reported once; backups also report when they work again.
