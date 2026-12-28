# JadroMedia catalogue

Core enables the read-only catalogue when JADRO_MEDIA_BINDINGS_FILE points to a protected host-managed JSON file. Keep it outside the repository, readable by Core and writable only by the host administrator. The object is keyed by Jadro operator UUID. Each value has jellyfin_user_id and token fields from a dedicated, non-admin Jellyfin account. Limit that provider account to its intended libraries. Provision its token using the MediaBrowser authorization scheme and the broker device ID jadro-media-broker. Never use a global Jellyfin API key, an administrator access token, or the same provider account for separate household users.

GET /v1/media/libraries lists visible libraries. GET /v1/media/items supports kind, library, q, genre, sort, offset and limit. A library filter must identify one of the caller's visible libraries. The next_offset value is null on the final page. Responses omit upstream paths, raw provider data and tokens. Every request validates the Jadro session and the bound Jellyfin identity before querying local Jellyfin. Remove a binding atomically to deny subsequent requests. A request already authorized may finish.

Core only contacts the Jellyfin service on loopback. Missing bindings or invalid provider identities deny access. A stopped provider produces a service error, rather than fixture content. Use the playback routes below to start an authenticated stream.

See the OpenAPI contract and deterministic fixtures for integration. No WebSocket or Protobuf changes are needed for these reads.

GET /v1/media/home reads Continue Watching and recently added titles for the bound Jellyfin user. Featured shows up to six recently added movies or series. GET /v1/media/items/{id} uses the provider’s per-item authorization endpoint and returns 404 for inaccessible items; series include separate seasons and episodes arrays, a season includes its episodes, and children_truncated tells when there are more than 200 episodes. Media item progress is a ratio from zero to one when the provider supplies a runtime. It is null when unavailable. Progress here reflects Jellyfin's existing user data. These read endpoints do not start playback.

## Authenticated artwork
GET /v1/media/items/{id}/artwork/poster and GET /v1/media/items/{id}/artwork/backdrop return a JPEG image with Cache-Control set to no-store. Send the same Core authorization as for item details. Requested image bounds are 480 by 720 for posters and 1280 by 720 for backdrops. An inaccessible item or missing image returns 404. Clients can render a placeholder for either case. The paths are relative to Core and contain no provider credentials. These image reads use REST and add no Protobuf messages or WebSocket events.

## Personal playback state

PUT /v1/media/items/{id}/progress accepts position_ms, watched, or both. The position uses milliseconds and cannot exceed the verified runtime. Core checks visibility before updating the bound Jellyfin user's state. Non-playable containers such as series cannot receive positions or watched flags from this endpoint.

PUT and DELETE /v1/media/list/{id} set or clear the item as a favorite. GET /v1/media/list returns the caller's favorites. GET /v1/media/history returns watched titles ordered by the provider's play date. Both lists accept offset and limit and return next_offset. Bindings for the same Jellyfin user cannot be shared by two Jadro operators; both are denied until the duplicate mapping is removed. Client tokens and paths remain private.

## Genre and episode discovery
GET /v1/media/genres lists the genre names in all visible libraries, or in one with library={id}; kind=movie or kind=series narrows it to movies or shows. Pass a library ID from GET /v1/media/libraries, then follow next_offset until it is null. Each name can be sent as genre to GET /v1/media/items. Episodes include series_id and series_name where the provider supplies them. These reads add no Protobuf or WebSocket messages.

## Authenticated Direct Play

POST /v1/media/playback with item_id starts a session for a visible movie or episode. It ends after 15 minutes without use; an open stream or any request for it renews it. The response contains id, a relative url, mode direct, and expires_in_seconds. Resolve url against the authenticated Core origin and carry the same operator authorization on every GET, HEAD and seek. The URL alone conveys no access, so a player that cannot send authorization must use an authenticated transport. GET and HEAD accept a single HTTP byte Range and preserve the upstream length and range headers. Start a fresh session on expiry or after a Core restart. DELETE /v1/media/playback/{id} cancels the session. Open responses recheck authorization and library visibility periodically. Use the existing progress endpoint for resume position and watched state.

Pass mode remux or transcode to select a converted stream. Remux requests a Matroska container and copies compatible video and audio codecs. Transcode uses MP4 with H.264 and AAC. Its max_height may be 240, 480, 720 or 1080. These values are output-height caps. The encoded resolution can be lower, so display the decoded dimensions as the actual playing resolution. Converted modes can select an audio_index and start_ms. Transcode also accepts subtitle_index for burn-in. Fetch GET /v1/media/items/{id}/playback-options before selecting tracks and modes. It returns indices from the chosen provider source with safe codec, language and title metadata.

Pass delivery hls with mode transcode for a stream in pieces: url is then an HLS playlist at /v1/media/playback/{id}/hls/main.m3u8 that covers the whole title, and players jump in it without a new session. start_ms is refused there. Each piece needs the same authorization as other streams, and names in the playlist reveal nothing about the provider. Players that insist on fetching pieces themselves need a transport that adds the authorization, such as a relay on the loopback interface. Stopping the session also ends the conversion.

For converted streams delivered as one file, seeking starts a new playback session with start_ms. Byte Range applies to Direct Play. Only four converted stream requests can run concurrently across Core. On cancellation or authorization loss, Core closes the upstream response. Use the existing progress endpoint to record the final playback position.

## Household media requests
POST /v1/media/requests creates a pending request from title, kind (movie or series), and optional year. It returns an existing active request when that account repeats the same request. GET /v1/media/requests returns the caller's requests. Authorized approvers can pass all=true. Follow next_offset for more rows.

An administrator can grant or revoke the media.approveRequests permission through PUT /v1/media/request-approvers/{id} with enabled. Administrators and delegated approvers use POST /v1/media/requests/{id}/{decision}. Valid transitions are pending to approved or declined, and approved to available. Send a JSON object with a reason when declining. The available action records a manual confirmation and publishes a notification to the requester in the same transaction. It does not acquire media or check a download queue.

GET /v1/media/requests/notifications?after={cursor} provides the caller's persistent availability notifications in ascending order. Save the returned cursor after handling a batch. These routes require an operator session and use REST. They add no Protobuf messages or WebSocket events.

## Managing libraries

Administrators manage Jellyfin's libraries when the host gave Core access to do it. Run `sudo python3 deploy/jellyfin/library-access.py` on the server: it asks for the Jellyfin administrator's name and password, keeps only a token of its own device (`JADRO_MEDIA_ADMIN_FILE`), and names the folders that libraries may use (`JADRO_MEDIA_FOLDERS`, paths inside Jellyfin's container, `/media` unless told otherwise). `--remove` takes the access away. Core uses this token for the routes below and for nothing else; watching still goes through each person's own account. The capability is `media.manage`.

- `GET /v1/media/setup` has everything for the page: each library with its folders, how many titles it has and who may see it, all active accounts, and how the last scan went or how far the running one is. A library's `id` is null for a moment after it was renamed.
- `GET /v1/media/folders?in={name}` lists the folders there are, one level at a time. Names are relative to the allowed folders; paths on the server don't leave Core.
- `POST /v1/media/libraries` makes one from `title`, `kind` (`movies`, `shows` or `music`), `folders` and `people`. `PATCH /v1/media/libraries/{id}` changes the title or the folders. **Its answer has the library's `id`, which changes with the title**; everybody's access moves along. After a new title Jellyfin reads the library in again, so its titles are away for a moment, or for minutes if there are many; places, watched marks and My List come back with them. A folder belongs to one library only, also when one lies in the other.
- `DELETE /v1/media/libraries/{id}` removes the library and never a file. Access to it ends, also for a later library of the same name.
- `PUT /v1/media/libraries/{id}/people` lets exactly the listed accounts see a library. For somebody without a media account Core makes one, limited to that library before it can be used, and keeps its token in the database (`media_links`). Accounts in the host's bindings file stay as they are, and only their libraries change. An account that may see no library can't watch and has no `media.watch`.
- `POST /v1/media/scan` looks for new titles in all libraries. The scheduled action `media.scan` does the same and waits for the end.

Every change is written to the audit log. Errors come with a sentence for the person.

## Authorized download queue

A signed-in Jadro administrator can list qBittorrent entries in the jadro-authorized category with GET /v1/media/downloads. The response includes provider state, total and downloaded bytes, transfer speed in bytes per second, and progress from zero to one. Follow next_offset for additional rows.

POST /v1/media/downloads/{hash}/{action} supports pause, resume, retry (recheck existing data), and cancel (remove the queue entry while preserving files). The response confirms that the provider accepted the action. Core audits both the requested action and the provider acceptance.

These routes are enabled only when JADRO_QBITTORRENT_CREDENTIALS_FILE points to a host-managed, Core-readable file. The file contains username and password. The broker contacts qBittorrent over IPv4 loopback port 18080 using server-side credentials, which are excluded from API responses. Administrators can discover the configured broker through media.downloads on the account profile. These REST endpoints add no Protobuf messages or WebSocket events.
