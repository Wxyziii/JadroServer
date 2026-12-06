# Ubuntu 24.04 LTS deployment

Use a fresh Noble staging host. Install ca-certificates, curl, openssl, sqlite3 and restic. Put the Core database under /var/lib/jadro-core on the SSD. Use separately mounted storage for user files, games, containers, repositories and media.

1. Build and test the Linux binaries. Stage the release with bash deploy/install.sh --fresh-host RELEASE_ID BIN_DIR as root.
2. Provision a trusted TLS chain with SANs for the chosen service names. Configure Core and Agent using the supplied environment examples. Generate distinct admin and Agent secrets using OpenSSL rand with 32 random bytes in hex. Give the corresponding service group read access to its files and keep root ownership.
3. Enable and start jadro-core, then query /readyz with the trusted CA. Issue an enrollment token and place it in the Agent enrollment file. Start jadro-agent and verify inventory and telemetry. Remove the enrollment file after successful registration.
4. Restrict management access to loopback or explicitly authorized private LAN and tailnet peers. Test both address families. Docker supports Noble and its Compose plugin. Review Docker port publishing separately from UFW. Configure individual Samba share bindings and validate with testparm. [Docker](https://docs.docker.com/engine/install/ubuntu/) · [Tailscale](https://tailscale.com/docs/install/linux)
5. Initialize an encrypted Restic repository on the USB filesystem. Configure the service using the variables required by deploy/backup.sh. Choose an absolute-path allowlist of selected data. The script captures SQLite through the online backup API. Quiesce active game worlds or supply their application-consistent exports. Test the backup service and restore before enabling the timer.

## Upgrade, rollback and removal

Back up the database, stage the new release and stop both services. Atomically replace the /opt/jadro/current symlink, start Core and verify readiness, then start Agent. Roll back with the previous link and restore the verified pre-upgrade database if schema compatibility changed. Move the stopped DB, WAL and SHM aside together before restoring.

Disable and stop Core, Agent and the backup timer for uninstall. Wait for any running backup, remove the service files, then reload systemd. Retain the database, credentials and backup repository under the operator's retention policy.

Use `deploy/activate.sh RELEASE_ID HTTPS_READINESS_URL CA_FILE` for a stopped-service release switch and readiness check after taking a verified backup. The script leaves both services stopped when Core readiness fails. Restore the compatible database before switching back if the newer release applied migrations.

Configure JADRO_BROWSER_ORIGIN only when hosting the browser client on that HTTPS origin. JADRO_AUDIT_RETENTION_DAYS defaults to 180. JADRO_OFFLINE_SECONDS defaults to 360 and should exceed the longest Agent polling interval plus expected network delay. Configure a new Agent credential atomically on disk and restart the Agent after rotation.

Set JADRO_MONITORED_UNITS to a comma-separated list of up to 16 Linux systemd service names for failure notifications. The Agent reads these states with systemctl show.

Optional SMART monitoring runs as a separate local collector. Install smartmontools and put a JSON object of friendly labels to stable /dev/disk/by-id paths in root-owned /etc/jadro/smart-devices.json. Give it mode 0600. Start jadro-smart.service and inspect its root-controlled snapshot before enabling jadro-smart.timer. The collector only reads health and attributes and skips unsupported or standby devices. Agent reads the filtered snapshot without access to raw disks. [smartctl reference](https://manpages.ubuntu.com/manpages/noble/man8/smartctl.8.html)
