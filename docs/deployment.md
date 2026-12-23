# Ubuntu LTS deployment

Use Ubuntu 26.04 LTS for new deployments. Ubuntu 24.04 LTS remains supported. Install ca-certificates, curl, openssl, sqlite3 and restic. Put the Core database under /var/lib/jadro-core on the SSD. Use separately mounted storage for user files, games, containers, repositories and media.

1. Build and test the Linux binaries. Stage the release with bash deploy/install.sh --fresh-host RELEASE_ID BIN_DIR as root.
2. Provision a trusted TLS chain with SANs for the chosen service names. Configure Core and Agent using the supplied environment examples. Generate distinct admin and Agent secrets using OpenSSL rand with 32 random bytes in hex. Give the corresponding service group read access to its files and keep root ownership.
3. Enable and start jadro-core, then query /readyz with the trusted CA. Issue an enrollment token and place it in the Agent enrollment file. Start jadro-agent and verify inventory and telemetry. Remove the enrollment file after successful registration.
4. Restrict management access to loopback or explicitly authorized private LAN and tailnet peers. Test both address families. Docker supports Noble and Resolute and its Compose plugin. Review Docker port publishing separately from UFW. Configure individual Samba share bindings and validate with testparm. [Docker](https://docs.docker.com/engine/install/ubuntu/) Â· [Tailscale](https://tailscale.com/docs/install/linux)
5. Initialize an encrypted Restic repository on the USB filesystem. Configure the service using the variables required by deploy/backup.sh. Choose an absolute-path allowlist of selected data. The script captures SQLite through the online backup API. Quiesce active game worlds or supply their application-consistent exports. Test the backup service and restore before enabling the timer.

## Upgrade, rollback and removal

Back up the database, stage the new release and stop both services. Atomically replace the /opt/jadro/current symlink, start Core and verify readiness, then start Agent. Roll back with the previous link and restore the verified pre-upgrade database if schema compatibility changed. Move the stopped DB, WAL and SHM aside together before restoring.

Disable and stop Core, Agent and the backup timer for uninstall. Wait for any running backup, remove the service files, then reload systemd. Retain the database, credentials and backup repository under the operator's retention policy.

Use `deploy/activate.sh RELEASE_ID HTTPS_READINESS_URL CA_FILE` for a stopped-service release switch and readiness check after taking a verified backup. The script leaves both services stopped when Core readiness fails. Restore the compatible database before switching back if the newer release applied migrations.

Configure JADRO_BROWSER_ORIGIN only when hosting the browser client: the exact HTTPS origins it is opened at, separated by commas. Core serves the browser client itself when JADRO_WEB_ROOT names a folder with its files (JadroApp `web/`): plain files of known types below that folder, everything outside `/v1/`, with a strict Content-Security-Policy. Links that lead out of the folder are refused. Leave it unset to serve no pages. JADRO_AUDIT_RETENTION_DAYS defaults to 180. JADRO_OFFLINE_SECONDS defaults to 360 and should exceed the longest Agent polling interval plus expected network delay. Configure a new Agent credential atomically on disk and restart the Agent after rotation.

Set JADRO_MONITORED_UNITS to a comma-separated list of up to 16 Linux systemd service names for failure notifications. The Agent reads these states with systemctl show.

Optional SMART monitoring runs as a separate local collector. Install smartmontools and put a JSON object of friendly labels to stable /dev/disk/by-id paths in root-owned /etc/jadro/smart-devices.json. Give it mode 0600. Start jadro-smart.service and inspect its root-controlled snapshot before enabling jadro-smart.timer. The collector only reads health and attributes and skips unsupported or standby devices. Agent reads the filtered snapshot without access to raw disks. [smartctl reference](https://manpages.ubuntu.com/manpages/noble/man8/smartctl.8.html)

## Production bootstrap and recovery

Run the integrated release's provisioning wrapper on an inspected Ubuntu 26.04 or 24.04 LTS host. The wrapper preserves bootstrap credentials, stages binaries through the normal installer, restricts gRPC to loopback, and verifies a fresh Agent sample before enabling both services.

```sh
sudo python3 deploy/provision.py RELEASE_ID /path/to/linux-binaries --install-packages
```

The initial HTTPS listener is 127.0.0.1:8443. To use native clients on the LAN, establish an assigned private address and verify firewall restrictions from an allowed and denied source before running with `--listen PRIVATE_IP --private-access-verified`. The TLS certificate covers the selected address and localhost. Choose the final listener before generating the first certificate. The provisioning script verifies and reuses existing trust and refuses a certificate that does not cover the chosen address. Export only the public certificate at `/etc/jadro/ca/ca.pem` to clients. Keep the CA key, admin token and Agent token private.

Add `--drive /srv/storage FILESYSTEM_UUID` only after confirming the mount, device, contents, permissions and filesystem. The wrapper verifies the live UUID, requires an existing writable native Linux filesystem, and adds a systemd mount dependency and a narrow write path for the Drive users directory. It leaves the rest of the volume alone. Prefer this control to broad ownership changes. Docker, Samba and Tailscale still require site-specific setup and testing.

For an upgrade, stage the new release, make and verify a current database backup, and activate through the existing release-switch script. Review migration compatibility before rollback. The bootstrap wrapper refuses to switch an existing active release automatically.

On an inspected backup mount, run the backup wrapper with the verified UUID. Use `--init-empty` only for a new repository after inspecting the USB drive and choosing an unused repository directory. Neither wrapper partitions, formats, force-mounts or erases storage.

```sh
sudo python3 deploy/provision-backup.py /srv/backups FILESYSTEM_UUID --init-empty --verify
```

The backup defaults to Core SQLite and `/etc/jadro`. Review the root-owned selection file at `/etc/jadro/backup-paths.txt` before adding personal or workload data. The verification command writes a backup and restores the Core database and configuration to an isolated temporary directory on the backup mount. It checks SQLite integrity and configuration bytes. Successful verification enables the timer. Export a recovery copy of `/etc/jadro-backup-password` to a separate secure destination. A connected USB backup does not provide off-site recovery.

The backup wrapper records the latest run in /var/lib/jadro-backup-status/latest.json on the system volume. It remains available when the external backup volume is absent. The directory is root-owned and Core's group can read the file. Only the wrapper updates it. Use the admin-only /v1/backups/status endpoint for the recorded phase and result, and inspect systemd logs locally for diagnostics.

Set JADRO_BACKUP_KEEP_DAILY, JADRO_BACKUP_KEEP_WEEKLY and JADRO_BACKUP_KEEP_MONTHLY in the backup service environment to override the default retention counts of 7, 4 and 6. Each count accepts 1 through 99. Apply schedule changes with a systemd timer drop-in. The runner publishes a sanitized inventory after the repository check and retention pass. It flags free space below the larger of 1 GiB or 10 percent of the destination capacity.

Enable manual backup requests only after the scheduled repository has passed restore verification. Enable jadro-backup-request.path and set JADRO_BACKUP_MANUAL=1 and ReadWritePaths=/var/lib/jadro-backup-requests in a Core systemd drop-in, then restart Core. The API creates a fixed empty marker in the dedicated request directory shared between Core and the backup dispatcher. An activated systemd helper consumes only that marker and starts the existing backup unit with its root-managed policy. The API audits the requester and accepts no destination, path, command or environment changes.

To report the live backup destination, set JADRO_BACKUP_STATUS_MOUNT and JADRO_BACKUP_STATUS_UUID in Core's environment using the same path and filesystem UUID as the backup runner. This gives Core no write access and does not alter backup configuration. Both settings are optional.

For an existing multi-volume registry, run python3 deploy/drive-registry.py as a local host administrator. Use list to inspect configured IDs. Use register ID with --name, --mount and --uuid for a previously mounted, writable native filesystem with a prepared users directory. Include --shares-backup-device when applicable. Configure the service sandbox write path before starting Core. Use unregister ID --confirm-remove ID with Core stopped after reassigning defaults and reconciling pending transfers. This removes the registry entry and preserves the filesystem. The tool saves the prior registry under /var/lib/jadro-maintenance before updating it. Restart Core to apply an updated registry.

To enable administrator-managed retention, set JADRO_BACKUP_MANAGE_RETENTION=1 in Core and JADRO_BACKUP_MANAGED_RETENTION=1 in the root-owned backup environment. Grant Core its existing narrow write path to /var/lib/jadro-backup-requests. With the flags off, host retention continues to apply. When enabled, the backup wrapper validates the requested counts before running its existing Restic retention step.

### Backup schedule requests

Install the schedule controller and its units with the backend deployment. To enable this optional administration route, keep the standard backup timer active, enable jadro-backup-schedule.path and set JADRO_BACKUP_MANAGE_SCHEDULE=1 for Core, using the existing backup request write directory. Run jadro-backup-schedule.service once at enablement to reconcile any saved request. With no request, the controller leaves the existing timer alone. It validates requests as a fixed UTC calendar and changes only its own backup timer override. It needs no Restic credentials and preserves retention, timer jitter and the persistent timer setting.

### Backup verification and rollback

The host administrator can set two optional values in the root-controlled backup
service environment. Keep a protected copy of the prior environment and runner,
inventory helper and service unit together before upgrading.

* JADRO_BACKUP_EXCLUDES points to a root-owned Restic exclude file. Protect its
  parent directories from other writers. Review a dry run on staging, including
  recovery configuration. An excluded Core database fails the readback gate.
* JADRO_BACKUP_CHECK_PERCENT defaults to 0 for a structural check. Integers
  1 through 99 also sample that percentage of packs. Set 100 to read all data.
  Allow for additional disk traffic and time before the next timer activation.

Every run compares the database from the newly reported snapshot with the
online SQLite copy before retention. A failed comparison stops expiration and
leaves the snapshot for investigation. Check the repository_check phase and
service journal. This check covers only SQLite. Continue isolated recovery
drills for other files. The unit lowers relative CPU and I/O scheduling weights
and requests memory reclaim above half of system memory.

For rollback, pause the timer and manual dispatch, wait for any run to finish,
restore the saved files as a set, reload systemd and resume the previously
enabled triggers. No database schema or repository format change is required.
Run python3 -m unittest discover -s scripts -p test_backup_restic.py with
Restic installed for a disposable encrypted round trip.
