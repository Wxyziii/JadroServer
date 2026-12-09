# Media download staging

This Compose project runs qBittorrent, Prowlarr, Radarr, and Sonarr on a dedicated Docker-internal network. It is for isolated provider acceptance with rootless Docker. The images are pinned to Linux amd64 manifests. The project publishes no host ports. Use only synthetic or explicitly authorized media in this project.

Create a fresh directory on the verified workload disk. Copy compose.yaml there. Under it, create downloads and separate config directories for qbittorrent, prowlarr, radarr, and sonarr. Give these directories to the host UID and GID mapped to container user 1000 by the rootless daemon. The Compose project uses those directories without creating missing bind paths.

Use the rootless daemon to validate the rendered project and start the four services. Verify the qBittorrent Web API rejects unauthenticated calls. Check the three Arr services using their internal health endpoints. Keep provider configuration inside the dedicated private directories. For cleanup, bring down the same Compose project before disposing of its synthetic directory.

This project is a staging fixture. Production acquisition needs source authorization, credential provisioning, a broker for administrative actions, and a verified destination for completed media.
