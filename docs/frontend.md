# Frontend integration

Use HTTPS REST under /v1. Existing bootstrap and machine-scoped bearer credentials remain valid. Administrators use POST /v1/operators to provision an admin or member and PUT /v1/operators/ID/machines/MACHINE to set member capabilities. Member machine listings and resource access use these assignments. An administrator can remove a machine assignment or disable an operator. Disabled operators lose their sessions.

## Authentication

- Native clients send username and password to POST /v1/session, then send the returned token as an Authorization bearer. Store the token in OS credential storage. DELETE /v1/session revokes it.
- Same-origin browsers send the same JSON with browser set to true. Core returns an HttpOnly, Secure, SameSite=Strict cookie and a response without a bearer. Set JADRO_BROWSER_ORIGIN to the exact HTTPS origins, separated by commas, and serve or proxy the browser client there. Browser session establishment, mutations and WebSocket upgrades require a matching Origin. DELETE /v1/session also clears the browser cookie.
- Browser and legacy native sessions expire 180 days after login. Sessions issued before the change retain their original expiration. WebSocket sessions use the same expiration as REST. Existing WebSockets recheck access at most every five seconds without events, and on event delivery. Use REST to reconcile after reconnect.

A local provisioning example after starting Core with an admin token file and a trusted loopback CA:

```sh
curl --cacert ca.pem -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  --data-binary @operator.json https://localhost:8443/v1/operators
```

The private operator.json should contain username, password and role. Use a synthetic test account and a fresh password of at least 12 bytes. Delete the provisioning file after use. For a local environment and temporary TLS/database setup, see the [testing guide](testing.md).

## Events and telemetry

Connect to WSS /v1/machines/ID/events with a native bearer or browser cookie. Messages contain type, machine_id and data. Existing types are machine.enrolled, telemetry.sample and job.updated. Phase 2 adds notification.created. Its data contains id, recorded_at, kind and target. Kinds are machine.offline, machine.online, job.failed and service.failed. Job updates use queued, running, succeeded and failed. Read diagnostic output over REST. The WebSocket stream has no replay. Use the paginated /notifications endpoint for persisted notifications after reconnect.

An operator can read and update their infrastructure notification preference with GET or PUT /v1/identity/notification-preferences. The JSON field is infrastructure_enabled and defaults to true. Muting returns empty authorized notification history and suppresses future notification.created frames on existing authorized streams. Telemetry and job frames continue. Unmuting restores access to retained history. Preferences never grant machine access.

Lists use after and limit, up to 100 results. next_after is the final returned row ID or null on an empty page. Timestamps are Unix seconds. Telemetry continues reporting bytes and CPU percent. The additive hardware object has arrays for detected GPUs, CPU temperatures and disk I/O, with temperatures in milli-Celsius and disk I/O as cumulative counters. Old reports and operating systems without an implementation can return null hardware or empty arrays. Missing GPU utilization is null. A sample may report total RAM in hardware.memory alongside the existing memory_used_bytes field. Linux reports swap total and used bytes in hardware.memory.swap. A zero total means there is no configured swap. A null or missing field means the Agent did not report the metric. Linux hardware reporting is experimental because sensors depend on drivers and permissions. The [Drive API](drive.md) is experimental. The [Docker workload API](docker.md) is experimental and administrator-only. Docker jobs use the existing job.updated state events and a separate result endpoint.

Use HTTP status for failures. Handler errors include an error object with code and message. Framework rejections can return plain text.

Telemetry may also contain units with the configured Linux systemd service names and active states. A transition into failed creates one durable service.failed notification.

When the optional Linux SMART collector has a fresh report, telemetry includes smart_disks with device labels, health and available counters. An empty list indicates no available reading. Each disk carries the collector's observed_at time. Serial numbers and sysadmin device paths are excluded.

## Backup status

Administrators can call GET /v1/backups/status to read the latest local backup run. The response contains a run state, the latest phase, the last run's destination identity check, start and finish times in UTC Unix seconds, and the completed wrapper's exit code. Before a wrapper run publishes status, state is never_run. A running record reports the most recent completed phase transition and can survive an abrupt machine or process stop. Treat old running timestamps as stale and consult systemd locally. Destination verification describes the recorded run and does not probe current disk presence or guarantee a successful restore.

The endpoint reads a bounded status record written by the backup service. It provides no repository paths, filenames, credentials, raw logs, progress percentage, or write actions. API clients can poll it. An unreadable or invalid record returns 503.

Administrators can poll GET /v1/backups/inventory for the most recent verified repository inventory. It includes destination capacity and free bytes, a low-capacity flag, applied retention counts, and up to 64 recent snapshots. Snapshot entries expose only a Restic ID and a creation timestamp. All timestamps use UTC Unix seconds. Capacity describes the destination at observed_at and can outlive a disconnected disk. Consult GET /v1/backups/status for the latest run and destination check. The inventory route returns 404 before a verified inventory exists.

GET /v1/backups/history is administrator-only and lists up to 64 recorded completed attempts, newest first, using the existing BackupStatus fields. It returns an empty items array before the first recorded completion. Running attempts are available through status. A process interruption before a completion is recorded can leave an old running status without a history entry.

POST /v1/backups/runs queues the existing local backup configuration and requires administrator authorization. When enabled, a successful request returns HTTP 202 with an empty body. Requests can coalesce with one another or an already active scheduled run. Show acceptance separately from completion and poll status and history. The endpoint returns 404 when the host has not enabled manual requests.

GET /v1/backups/destination is administrator-only and checks the configured host filesystem at request time. It reports unconfigured, unavailable, wrong_filesystem, read_only or available. A null capacity means Core could not verify its view of the same filesystem. Use the backup inventory and history for outcomes and repository information.

GET /v1/backups/run-health is administrator-only. It reports never_run, running, stale, unverified, succeeded or failed with the recorded timestamps. Stale means the latest record says the backup was running and systemd confirms the backup service is now inactive or failed. Unverified means Core could not confirm the state of a recorded running backup. Poll this route for current run health and use status and history for the phase and recorded outcome.

On Linux, POST /v1/drive/transfer-jobs accepts kind=directory for recursive copies and cross-volume moves. Existing callers can omit kind for a regular-file transfer. Poll the same Drive job endpoints for progress and outcomes. See the Drive contract for directory checksums and recovery.

Telemetry, notifications and audit history accept inclusive since and until filters in Unix seconds. The default asc mode keeps after and next_after. To read newest first by record ID, request order=desc and use next_before as the exclusive before cursor on the next request. Keep the same time filters while paging.

For a chart of a long time, GET /v1/machines/ID/telemetry takes every=SECONDS and returns only the last reading of each stretch.

New Agents provide sampled_at in Unix seconds from the Agent clock, uptime_seconds, and up to 256 logical CPU readings in cpu_cores. frequency_mhz is null where the platform does not report a value. Older samples may omit these fields. An empty CPU array or null uptime indicates missing measurement on that sample. In telemetry.sample WebSocket messages, data.recorded_at is the server timestamp of the same stored sample. Use it to match the REST record even when clocks differ.

Recycle Bin entries include size_bytes and deleted_at. On Linux, show an irreversible deletion confirmation for the explicit IDs, then POST them with confirm=true to /v1/drive/trash/purge. Keep failed IDs for retry. See the Drive API contract for batch limits and per-entry statuses.

Drive volume discovery returns the authenticated operatorâ€™s allowed volumes, each volumeâ€™s quota_bytes, and the default to use when Jadro-Drive-Volume is omitted. A direct request to a configured but restricted volume receives HTTP 403. Refresh discovery when a previously allowed volume is denied.

GET /v1/drive/uploads discovers resumable uploads for the selected volume and operator, ordered by newest activity. It includes the destination path, declared size, current offset, and last update in Unix seconds. Use the existing upload status and cancellation routes with the returned ID.

Administrators can GET /v1/backups/retention for the requested policy and PUT a policy with confirm=true where the host enables the feature. The policy has daily, weekly, and monthly snapshot counts from 1 to 99. A null request means the host defaults apply. Show the requested policy separately from the effective counts published by the last verified backup inventory. Require a confirmation describing that retention can remove old snapshots.

Drive volume discovery includes trash_retention_days. Null means automatic Recycle Bin retention is disabled. Show the duration and explain that legacy entries without a recorded deletion time remain available for manual purge.

Send Jadro-File-SHA256 on upload completion to verify the full staged file before publication. Use a lowercase hexadecimal SHA-256. A mismatch returns 409 and leaves the upload staged. Set sha256=true on GET /v1/drive/files to request the same header for files up to 256 MiB. For ranged downloads it describes the whole file. Clients can hash larger downloads as they stream.

GET /v1/drive/thumbnail returns a private PNG thumbnail of a JPEG, PNG or HEIC still image at the supplied path in the selected volume. Thumbnails fit in 256 by 256 pixels. Fall back to a file icon on 413 or 415 and retry briefly on 429. Continue to use the existing text preview endpoint for plain text.

GET /v1/drive/shared discovers shared workspaces and the callerâ€™s effective access. Follow /v1/drive/shared/{id}/entries, /files and /directories. Use the separate private Drive routes for private files. A revoked workspace disappears from discovery and returns 404.

Shared workspaces expose resumable uploads, ranged download and its optional SHA-256 header, search, usage, text preview, thumbnails, rename, file copy, and Recycle Bin restoration under /v1/drive/shared/ID. Use the same payloads and limits as the private endpoints. The share selects its own volume. A writerâ€™s upload reservations are visible and mutable only to that operator.

Administrators can apply host-edited shared grants with POST /v1/drive/shared/policy/reload, then refresh shared workspace discovery. Membership changes are audited. HTTP 409 means the registry also changes topology, owner, name or quota and must be applied through a restart.

For durable file and folder copies within a shared workspace, include its UUID as workspace in the existing transfer-job request. Use the workspace volume for source and destination. Shared copy jobs use the existing progress and cancellation routes while the submitter has write access.

Linux NVIDIA GPU samples can include encoder_percent, decoder_percent, vram_used_bytes, vram_total_bytes and driver_sampled_at in telemetry REST responses and telemetry.sample WebSocket events. The Agent polls the driver at most every 15 seconds and matches measurements to each DRM adapter by PCI address. Unsupported values are null. Encoder and decoder utilization measure the whole GPU and do not identify individual Jellyfin streams.

The account profile reports media.watch for a live, scoped Jellyfin binding and media.request for signed-in operators. Administrators and operators granted request approval receive media.approveRequests. The account capabilities media flag reflects playback access. These flags supplement endpoint authorization.

Shared workspace discovery accepts include_usage=true to return logical used_bytes and reserved_upload_bytes in addition to quota_bytes. Used bytes cover files, staged upload data and metadata, and Recycle Bin contents. Reserved bytes cover the unwritten portion of staged uploads. Both measurements are null when unavailable. A usage page contains at most eight visible workspaces. Pass next_after as after on the following request. Unpaged discovery skips usage scans. The list uses REST and adds no Protobuf or WebSocket messages.

## Photo library folders

GET /v1/photos/folders returns the signed-in account's private Drive folder selections and their revision. Start with revision zero and an empty list for a new account. PUT the same shape with the current revision and the selected folders. Core checks Drive access, validates each existing directory through its scoped Drive handle, and records the update in the audit log. On 409, reload the current selections before editing. Use an empty path for the root of the selected private volume. Inaccessible volumes are omitted from reads.

GET /v1/photos/items returns persisted, newest-first JPEG, PNG and HEIC still image records from the account's saved folders. The worker checks file size and high-resolution modification time and rereads image headers only for new or changed files. Each scan is bounded by folder depth and entry count. The worker skips disconnected or out-of-policy volumes. Core checks each returned file against current Drive confinement and its indexed signature.

Use next_before.modified and next_before.id as before_modified and before_id to fetch another page. Use order=captured to sort by verified capture time with modification time as fallback. In this mode, pass next_before.time and next_before.id as before_time and before_id. Revalidate until next_before is null, even if a page has no visible rows. Scan counters report the last stored outcome for each configured and authorized root. Use the existing Drive thumbnail route with the returned volume and path. The capture object includes available EXIF camera, lens, exposure, focal length and GPS values. taken_local preserves the camera's local capture time. taken contains UTC seconds only when a valid offset is recorded. Missing values are null. Existing JPEG and PNG rows are updated as their folders are scanned. The photos.heic account capability advertises support for HEIC still images up to 16 MiB. Thumbnail pixel limits also apply. Use Jadro-Drive-Volume for the returned volume. The catalogue uses REST and adds no Protobuf or WebSocket messages.

The photos.favorites capability in GET /v1/account advertises these controls. PUT /v1/photos/favorites/{id} favorites a currently visible photo for the signed-in account. DELETE removes that account's favorite, even if the file is disconnected or gone. Both calls return 204 on repeat. GET /v1/photos/items includes favorite on every returned item. Add favorites=true to either sort order to browse favorites with the same pagination. A favorite follows the catalogue ID, which is tied to the account, volume and path. A rename changes the ID. A missing file stays out of results while it is unavailable. Favorites use REST and add no Protobuf or WebSocket messages.

The photos.albums account capability advertises private albums. GET and POST /v1/photos/albums list and create them. PATCH /v1/photos/albums/{album_id} renames an album and DELETE removes it and its membership. The POST and PATCH bodies contain name. Names are trimmed and may contain up to 120 characters. The account can keep up to 256 albums. PUT and DELETE /v1/photos/albums/{album_id}/items/{photo_id} add and remove associations. Use album_id with GET /v1/photos/items to page through currently visible members. Membership follows photo IDs. Deleting an album leaves Drive files and favorites intact. Album operations use REST and add no Protobuf or WebSocket messages.

The photos.changes account capability advertises durable photo and album updates. Before a full refresh, call GET /v1/photos/changes without after and save next_cursor. Load the catalogue and albums, then pass the saved value as after. Follow next_cursor while has_more is true. A photo event returns the newest visible photo for that ID. A null photo removes the item from the local view. An album event asks the client to refresh its album listing or the displayed album members. If reset_required is true, retain the returned cursor, rebuild the local view, and resume from that cursor. Core requests a reset when the selected folders or a scanned root's availability change, or when an account has fallen more than 8192 events behind. Store each cursor with its server and account. The change feed uses REST and adds no Protobuf or WebSocket messages.

The drive.archive account capability advertises folder downloads. GET /v1/drive/archive and GET /v1/drive/shared/{workspace}/archive accept path relative to the workspace. Send an empty path for its root. For private Drive, send Jadro-Drive-Volume when selecting a nondefault volume. Save the application/x-tar response as a .tar file. The archive contains relative names, regular files, and directories, including empty directories. Unsafe entries produce an error. Core buffers a complete result before sending it and allows up to 32 MiB, 2048 entries, and 16 levels below the selected folder. Handle 413 by offering individual downloads and 429 by retrying after the current download finishes. These routes use REST.

When drive.sharedPurge is advertised on a Linux Core, the owner of a shared workspace can send a confirmed list of up to 100 entry IDs to POST /v1/drive/shared/{workspace}/trash/purge. Show the control on owned workspaces and require confirmation. Core audits each selected ID before deletion. A result carries a status for each ID. A retry after successful removal returns 404 for that entry. Shared writers retain the existing recycle and restore operations.

The drive.manageWorkspaces administrator capability advertises managed shared workspaces. POST /v1/drive/shared creates one with name, volume, owner, quota_bytes, and optional membership. Workspace volume and owner stay fixed after creation. GET /v1/drive/shared/admin lists managed workspace metadata. GET /v1/drive/shared/{id} shows its settings and membership. PATCH accepts the current revision and updates name, quota or the complete membership list. Access entries support an active user or a managed Identity group, with read or write access. Changes to a managed group affect workspace permissions on the next request. DELETE with the current revision archives the workspace and revokes access while preserving stored files. On 409, reload the current revision. Existing host-defined workspaces continue through their host policy.

The backups.schedule account capability advertises GET and PUT /v1/backups/schedule. The administrator sends policy with hour_utc, minute_utc and weekdays. Sunday is 0. Send an explicit null policy to remove the managed override and return to the host calendar. A 202 acknowledges the request. Poll the GET endpoint until the requested policy is applied. A pending policy leaves the applied value visible. Existing timer jitter and missed-run behavior continue to apply.

The drive.sharedEvents capability advertises WSS /v1/drive/shared/{workspace}/events with the existing session authentication. The drive.shared_changed message contains data.workspace and asks the client to refresh that workspace over REST. It covers committed file and folder operations, upload completion, successful background transfers, and Recycle Bin changes. On reconnect, refresh from REST before applying hints. Core rechecks workspace access on delivery and at intervals of five seconds. These events carry no paths, upload IDs, or actor details.

## Network share definitions (R16)

Check GET /v1/account for shares.definitions before showing the administrative
editor. Older releases omit this capability. Use the existing admin session and
browser CSRF rules. GET /v1/shares lists managed definitions only. The fixture
networkShareInventory in docs/fixtures.json is deterministic. Do not present this
as the inventory of host-configured Samba exports or assume SMB connectivity.
The apply, credentials, sessions and write flags are false. Keep those actions
hidden. No WebSocket frame or Agent RPC is added. Refresh after each mutation.

POST /v1/shares accepts an existing managed workspace ID and returns 201.

```json
{"name":"Family_Photos","workspace":"00000000-0000-4000-8000-000000000092","read_only":true}
```

GET /v1/shares/{id} returns the definition. PATCH accepts a revision and at least
one change, for example `{"revision":1,"name":"Family_Archive"}`. read_only is
requested policy only. State remains disabled until a separate activation feature
ships. Archived workspaces cannot be edited. DELETE /v1/shares/{id}?revision=2
returns 204 and preserves the workspace and files. At 409 refresh both the
definition and the workspace before retrying. Check 401/403 before displaying
administrative data. Schema errors may return plain text. Never submit passwords.
Use GET /v1/audit to inspect drive.share.created, drive.share.updated and
drive.share.deleted by definition ID. See docs/openapi.json for request limits.

### Share access preview

Gate the preview on shares.accessPreview. GET /v1/shares/{id}/access-preview
returns the definition revision and the current operator IDs with requested read
or write access. It includes the owner and expands the workspace's live group
membership. Disabled operators, operators without Drive permission, and operators
excluded by the volume policy are omitted. A read-only definition caps each entry
at read. Archived definitions return an empty list. Refresh after ACL, group,
volume or definition changes. A 409 means the complete policy cannot be resolved
because the host registry shadows the workspace or the candidate limit is exceeded.
The preview describes requested policy. Samba logins and sessions are separate.

The administrative definition and access preview contracts are published by
JadroServer. The full management contract proposed in JadroApp PR 9 uses
different response shapes for the same routes. Gate the definition editor on
shares.definitions and decode the inventory defined here. Keep the full
management UI gated on its own capability until the full contract is agreed.
