# Jadro Drive API

Drive is an opt-in backend for signed-in operators. Each operator has a separate files directory. Administrators signing in through an operator account get their own directory. Machine and bootstrap bearers carry no Drive authority.

## Configure

For Linux staging, set JADRO_DRIVE_MOUNT to the exact mounted filesystem path and JADRO_DRIVE_UUID to the expected filesystem UUID. Core refuses to start if findmnt cannot establish that mapping. Give jadro-core ownership of the mount's users directory and add a systemd ReadWritePaths entry for that directory. Keep users and the per-operator parent directories private to Core. Keep backup, containers, repos, games and other media outside this directory. The dev launcher creates a temporary Drive root and only binds loopback. Windows development supports uploads, reads and copies.

## Transfer

1. POST /v1/drive/uploads with path and size in bytes. The response contains id, offset and size.
2. PATCH /v1/drive/uploads/ID/bytes with up to 4 MiB of bytes and the Upload-Offset header. Use the returned offset even after a 409 offset conflict. GET the upload to resume from the offset on disk.
3. POST /v1/drive/uploads/ID/complete after all bytes are present. The target must be absent. DELETE the upload to cancel before publication.
4. GET /v1/drive/files?path=PATH streams the file as an attachment. With inline=true it is sent to be shown, for pictures, video, audio and PDF only; any other kind gives 415, because HTML or SVG could run a script. A single HTTP byte range, including a suffix range, is supported. For plain UTF-8 previews use /v1/drive/preview. Render the text as text, without interpreting HTML.

Browse /v1/drive/entries with path, a name cursor after, limit and an optional contains filter for a single directory. GET /v1/drive/usage returns per-operator logical byte counts for files, staged uploads and trash. Listing and usage work have scan bounds. Copy accepts a source and destination and copies regular files up to 256 MiB. Linux move and trash operations use atomic no-overwrite rename. Recycle preserves original paths for restoration. Restore into the existing original parent and resolve naming conflicts before retrying.

## Search

GET /v1/drive/search?contains=report&path=docs searches file and directory names under the signed-in operator's files directory. Omit path to search from the workspace root. The required contains value matches a case-insensitive substring of the name after trimming surrounding whitespace. Each hit includes name, kind, size, modified_at and a path relative to the workspace root. Reuse this path in Drive requests.

Results are sorted by path. Limit defaults to 50 and accepts 1â€“100. Pass the returned next_after as after with the same search parameters to continue. It is null on the final page. Results reflect the filesystem at each request and can change as files are updated. The optional max_depth counts levels beneath the selected path and accepts 1â€“16, with a default of 8. Search returns HTTP 413 if it encounters more than 50,000 entries within those levels. Select a smaller subtree or lower max_depth to retry. Directory symlinks are never followed.

WSS /v1/drive/events uses the same authentication and origin rules as machine events. Events include type and data, with types drive.upload_progress and drive.upload_completed. Data carries id, offset and size. Use the upload-status endpoint to reconcile after a disconnect. Progress events are live and per operator. Search returns results over HTTPS in the request response.

## Limits

This experimental branch provides direct file operations. Dedicated privileged integration for Samba shares, Syncthing and optional WebDAV, retention of abandoned uploads and background operation jobs are pending. External writers must have access only to their approved files directory. Drive rejects symlink leaves and symlinked parent directories. Linux also rejects multiply linked files on read. An open file can still change while an authorized external writer edits it. Mount and file-level policy should be validated before enabling shares.

Set JADRO_DRIVE_QUOTA_BYTES to override the default 50 GiB logical per-operator ceiling. Upload creation reserves the declared byte count. Copy and upload requests consider files, trash, staged bytes and remaining reservations. This is an application quota. Enforce separate filesystem quotas for external writers.

## Volume selection and availability

Authenticated operators can list the configured set with GET /v1/drive/volumes. The response contains the default ID, known aggregate available bytes, and per-volume availability and capacity. A null capacity means it is currently unknown. A configured volume can share the backup repository's physical device. This flag identifies backups that cannot protect against loss of that disk.

Set the Jadro-Drive-Volume header on file, transfer and recycle requests to select a specific volume. Omit it for the default. Paths, upload IDs and recycle IDs are local to their selected volume. A known unavailable volume returns HTTP 503 for filesystem operations. An unknown volume returns 404.

Native WebSocket clients can send the same selection header when subscribing to /v1/drive/events. Events keep their existing format and refer to the selected volume. Browser pages can't send headers with pictures, downloads and WebSockets, so any GET under /v1/drive may name the volume as volume=ID in the address instead. A header wins, and changes need the header. Use the upload status endpoint with the selected volume to reconcile transfers.

Operators can use their private workspace on each configured volume. Host administrators configure registration and the default in a root-owned JSON file named by JADRO_DRIVE_VOLUMES_FILE. Each volumes entry has a name, a root with path and uuid, and an optional shares_backup_device boolean. Set only one storage configuration mode. Existing single-root deployments keep their primary volume ID. Volume-specific access policies remain pending.


## Copy and move between volumes

POST /v1/drive/migrations accepts an operation of copy or move and source and destination objects with explicit volume and path fields. Both locations use the same authenticated operator workspace. The endpoint accepts regular files up to 256 MiB and returns the byte count, SHA-256 and a nullable source recycle ID. Use the existing same-volume endpoints when both paths are on one volume. The migration endpoint is synchronous and emits no additional event types.

Core serializes each operator’s Drive writes across volumes while copying, flushes and rereads the staged file, and publishes without overwriting the target. A move retires the source to its original volume's recycle bin only after the verified copy is durable. The recycle entry continues to count toward the source quota. When a request is interrupted after destination publication or an error occurs while recycling, inspect both locations. The destination can already be present and the source still live. An existing target produces a conflict and remains unchanged. The production scope excludes concurrent out-of-band writers to the same workspace.

## Background regular-file copies

POST /v1/drive/transfer-jobs or POST /v1/drive/copy-jobs accepts an optional operation (copy by default, or move) and source and destination objects with volume and path fields and returns HTTP 202 with an operator-scoped job. Use it for regular files up to 64 GiB, subject to destination quota and capacity. Copy jobs support same-volume and cross-volume destinations. Existing synchronous endpoints keep their size limits. On Linux, background moves transfer regular files across volumes and recycle the original only after verifying and persisting the destination. Use the existing same-volume move endpoint for an atomic rename. On Linux, set kind to directory to transfer a whole tree, including empty directories. The default is file. A directory copy may stay on the same volume. A directory move through the queue crosses volumes. Use the same-volume move endpoint for a rename.

GET /v1/drive/copy-jobs lists up to 50 recent jobs. Poll GET /v1/drive/copy-jobs/{id} for state, bytes copied, total bytes, estimated bytes per second, checksum, and any HTTP error status recorded by the worker. Throughput describes the copy pass and may be null during verification. Job progress uses REST polling and introduces no WebSocket events. A running job holds its operator’s write permit across volumes while reads remain available.

DELETE /v1/drive/copy-jobs/{id} sets a cancellation request while the job is queued or running. Once publication begins the cancellation returns HTTP 409. POST /v1/drive/copy-jobs/{id}/retry is available for failed jobs that never entered publication. A corrected or remounted destination can then be retried from the beginning. Jobs interrupted before publication requeue on Core startup and restart the copy rather than resuming later in the file. Any job interrupted during publication is marked interrupted and requires inspection of the destination. The stored checksum lets the operator reconcile a destination already published before the interruption. The worker never overwrites an existing target. Copies keep the source. For a move, source_recycle_id is reserved at publication and recorded before touching the source. For an interrupted move, inspect the source path, its recycle bin entry and the destination against the recorded checksum. Retry remains limited to pre-publication failures.

The queue is limited to 32 active jobs across the host and four per operator. The Core runs up to two transfers at once for different operators and runs one transfer at a time per operator. Deploy with a SQLite snapshot for rollback since the queue adds migrations 0006 through 0008.


Directory jobs reject symlinks, multiply linked files and special files. The limit is 10,000 entries, 48 directory levels and 64 GiB of file content before quota. Core stages a tree privately and verifies both the source and staged manifests before publishing the whole tree with a single no-overwrite rename. Existing destinations return an error without merging trees. After a successful cross-volume move, the original tree can be restored from the source volume's Recycle Bin.

For directory jobs the SHA-256 covers relative UTF-8 paths sorted lexicographically by path components, entry types, sizes and file digests. Each record starts with a big-endian unsigned 64-bit path byte length and then the path bytes. A directory ends with a zero byte. A file adds a one byte, a big-endian unsigned 64-bit file size and the 64 ASCII lowercase hex characters of its SHA-256. The root name is excluded.

Abandoned upload parts and reservations expire after seven days. Set JADRO_DRIVE_UPLOAD_EXPIRY_SECONDS from 86400 to 31536000 for another age, or to 0 to keep them. Cleanup runs for the same operator and volume when a new upload starts. It preserves a reservation while either part has been modified within that window.

GET /v1/drive/trash includes logical size_bytes and deleted_at as Unix seconds. Older entries use the timestamp of their metadata file when available. Large trees can return a null size. POST /v1/drive/trash/purge takes confirm=true and one to 100 explicit entry IDs from the selected volume. To empty the bin, confirm the collected entry IDs and submit them in batches. Each result includes the entry ID and status. A status of 204 confirms removal. When a purge has started, that entry is unavailable to restore. Keep its ID to resume an interrupted deletion.

In the host-managed registry, a volume can set operators to a list of operator IDs and quota_bytes to a positive logical limit per operator. Omitting operators preserves access for every Drive operator. An empty list denies all operators. The global default must remain accessible to all operators. The top-level operator_defaults map can assign an alternate permitted volume to an operator. Changes take effect when Core restarts. The worker applies the current registry to queued jobs before opening either workspace. List volumes to discover the caller’s allowed targets and default. The per-volume limit applies to Core operations and does not configure external SMB or Syncthing writers.

On Linux, set trash_retention_days to an integer from 1 to 3650 in an individual host-managed volume to opt into automatic permanent deletion. Core sweeps on startup and then hourly. It processes only existing workspaces of active operators who have access to that volume and only entries with a recorded deletion timestamp. Legacy entries remain available for manual purge. Each sweep attempts up to 32 expired entries per workspace. An unavailable volume is retried on a later sweep.

### Shared workspaces

The host-managed registry accepts top-level shared_groups and shared_workspaces maps keyed by canonical UUID. A group maps to a list of operator IDs. A workspace has name, volume, owner and quota_bytes fields and optional users and groups maps whose values are read or write. The owner has write access. A user receives the highest granted access across direct and group entries. Each authorized account must also pass the volume policy. All descendants inherit the workspace policy. After changing user or group membership in the protected host registry, an administrator can call POST /v1/drive/shared/policy/reload. New requests apply the updated policy immediately. Work that has already been authorized may finish. Topology changes, ownership changes, and quota changes require a restart. Core records each changed policy in its audit log.

Shared workspaces use distinct storage and a shared quota, independent from private files. Shared writes use the same workspace lock and established no-overwrite publication. The API supports listing, search, usage, ranged download, previews, thumbnails, file copies, moves, and Recycle Bin restoration. The direct file creation route remains limited to 4 MiB. Resumable uploads can reserve up to 10 GiB within the shared quota and are visible and mutable only to their original writer. Shared writes emit operator and workspace IDs to the Core journal. Existing private transfer, purge, SMB and Syncthing paths have their own configuration.

To queue a file or directory copy within a shared workspace, set workspace to its UUID on POST /v1/drive/transfer-jobs and use that workspace’s assigned volume for both ends. Write access is required at submission, during processing and before the worker enters publication. The queue uses the shared quota and workspace write lock. Job history remains scoped to the submitting operator and is hidden if write access is removed. Background moves and transfers to other workspaces require separate support.

## External changes in the open directory

For accounts with drive.directoryWatch, connect to the private or shared events
WebSocket with an optional URL-encoded watch query, for example
`/v1/drive/events?watch=Family%2FPhotos` or
`/v1/drive/shared/{workspace}/events?watch=` for the shared root. Use the same
session and volume as the directory listing. Connect before listing. Replace
the subscription on navigation. Omit watch for the original event stream.

Core compares direct child names, file types, sizes and modification times at
five-second intervals. The private event is
`{"type":"drive.directory_changed","data":{}}`. Shared clients receive the
existing drive.shared_changed event. Invalidate and refetch through authorized
REST routes on receipt and after reconnect. Coalesce duplicate hints from API
writes. No names or contents are sent. An inaccessible or deleted directory can
close the stream. Reconcile its parent and retry with backoff.

The limit is 64 watched sockets per Core, two simultaneous scans and 50,000
entries per directory. Watch only the open directory. Deep changes, transient
writes between scans and replacements with identical metadata may go undetected.
This mechanism does not synchronize SMB locks, implement a change journal or
trigger a full photo index. The existing photo indexer runs separately.

## Limits for large libraries

- Usage and quota checks count up to 2,000,000 entries and 256 levels per workspace.
- Folder downloads stream a tar archive of up to 100,000 entries and 64 levels, with no size limit.
  An error after the transfer has started aborts it, so a partial archive is never complete.
- Thumbnails accept JPEG, PNG and HEIC up to 64 MiB, 64 megapixels and 16,384 pixels on a side.
  Two decode at a time.
- The photo index scans folders of up to 500,000 entries and 48 levels. It decodes up to 2,000
  new or changed photos per pass and continues ten seconds later, keeping existing records meanwhile.
- Each volume serves up to eight reads and four changes at once. A change waits up to 30 seconds
  for the same account's previous change without holding a slot, then answers 429.
