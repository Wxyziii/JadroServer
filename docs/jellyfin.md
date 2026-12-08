# Jellyfin on the Jadro workload volume

The deployment uses the existing rootless Docker account. The official image is pinned by digest. Only loopback TCP 18096 is published. The container drops Linux capabilities and mounts media read-only. Store configuration, cache and media in separate directories on the verified workload filesystem. Create config, cache, media, media/movies, media/series and media/music as the rootless Docker account, using mode 0700. Confirm the mounted filesystem has the expected UUID with findmnt before creating directories or starting the service. Keep the actual mount identity and credential file paths in the private host inventory.

Set JADRO_JELLYFIN_ROOT to the verified workload directory. Use docker compose -f deploy/jellyfin/compose.yaml config and then up -d on a fresh or explicitly migrated installation. A container created with docker run must be stopped and removed before Compose can create one with the same name. Preserve all bind-mounted data during this migration and keep the old image digest for rollback. Never run this against an unverified or disconnected volume.

Complete the server wizard via localhost or an SSH local tunnel. Use a generated administrative password and keep it in the host's protected credential storage. Disable automatic port mapping. Create Movies, TV Series and Music with the corresponding media directories. Leave hardware acceleration disabled initially. Verify startup with the loopback health endpoint and Docker health status. The rootless Docker service must have user lingering configured for automatic service startup.

Keep the listener on loopback. A synthetic playback acceptance check identified an endpoint that served media without a session. External access needs a verified authentication layer with resource-level authorization before any LAN or Tailscale listener is enabled. Playback and library tests must use generated or otherwise authorized media. The health endpoint itself does not constitute an authentication check.

For rollback, stop only jadro-jellyfin. Preserve the config and media directories. Restore the previous pinned image and a compatible backup of config if applicable. Start with the same private mounts and loopback binding. Verify authenticated playback before restoring client access.

## Service monitoring

Install the health service and timer into the system unit directory. Enable the timer and append jadro-jellyfin-health.service to the Agent's existing JADRO_MONITORED_UNITS list. The check makes a bounded loopback request and requires Jellyfin to report Healthy. Its failed state uses the existing Agent service-failure notification path. Revalidate the effective watched-unit list and monitor after the next normal Agent restart.
