# JadroMedia catalogue

Core enables the read-only catalogue when JADRO_MEDIA_BINDINGS_FILE points to a protected host-managed JSON file. Keep it outside the repository, readable by Core and writable only by the host administrator. The object is keyed by Jadro operator UUID. Each value has jellyfin_user_id and token fields from a dedicated, non-admin Jellyfin account. Limit that provider account to its intended libraries. Provision its token using the MediaBrowser authorization scheme and the broker device ID jadro-media-broker. Never use a global Jellyfin API key, an administrator access token, or the same provider account for separate household users.

GET /v1/media/libraries lists visible libraries. GET /v1/media/items supports kind, library, q, genre, sort, offset and limit. A library filter must identify one of the caller's visible libraries. The next_offset value is null on the final page. Responses omit upstream paths, raw provider data and tokens. Every request validates the Jadro session and the bound Jellyfin identity before querying local Jellyfin. Remove a binding atomically to deny subsequent requests. A request already authorized may finish.

Core only contacts the Jellyfin service on loopback. Missing bindings or invalid provider identities deny access. A stopped provider produces a service error, rather than fixture content. Playback, progress and favourites are pending. Existing navigation does not advertise media playback based on this catalogue alone.

See the OpenAPI contract and deterministic fixtures for integration. No WebSocket or Protobuf changes are needed for these reads.

GET /v1/media/home reads Continue Watching and recently added titles for the bound Jellyfin user. Featured shows up to six recently added movies or series. GET /v1/media/items/{id} returns one visible item; series include separate seasons and episodes arrays and a children_truncated flag when there are more than 100 children. Media item progress is a ratio from zero to one when the provider supplies a runtime. It is null when unavailable. Progress here reflects Jellyfin's existing user data. These endpoints do not write progress or start playback.
