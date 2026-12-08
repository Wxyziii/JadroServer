# Trusted native devices

A native client opts in by adding `"device":{"name":"My PC"}` to `POST /v1/session`. The name is trimmed, must fit in 96 UTF-8 bytes, and cannot contain control characters after trimming. The response includes the bearer `token`, its eight-hour lifetime, the `device_id`, a `refresh_token` and its 180-day lifetime. The server allows up to 32 active devices per operator and returns 409 when the limit is reached. Browser sign-in and native sign-in without a device retain the existing 180-day session.

Send the refresh token as JSON to `POST /v1/session/refresh` over HTTPS. The request uses neither a cookie nor an Origin header. Success returns the same device ID, a new access token and a new refresh token. Each successful refresh resets the refresh expiry to 180 days and invalidates the previous access token. A 401 indicates an unusable credential. A rotated refresh credential presented again revokes its whole device, including the latest access token. Refresh serially per device, including across processes. A lost refresh response can require signing in again.

Keep the refresh token in the OS credential store and replace it after each refresh. Keep passwords out of persistent storage. Renew before the access token expires, then reconnect live WebSockets using the fresh bearer. WebSockets retain the existing authorization recheck on events and at most every five idle seconds. There is no new WebSocket event or Protobuf message.

`GET /v1/devices` lists active devices owned by the operator. Administrators can list all active devices. Results include IDs, names and Unix timestamps, without credential material. `DELETE /v1/devices/{id}` revokes a device and returns 404 for a missing or unauthorized device. A device bearer used with `DELETE /v1/session` signs out that device. Disabling an operator revokes all their devices and sessions. Account grants and roles are unchanged by trusted-device enrollment.

Core stores digests for active and consumed refresh tokens. Rotation, reuse detection, and audit updates commit together. Active and consumed credentials are removed when a device is revoked or expires. Audit rows record device IDs for creation, refresh, reuse and explicit revocation.

See the [OpenAPI contract](openapi.json) and [deterministic fixtures](fixtures.json). Migration 0010 adds trusted-device tables and a nullable session reference. Existing credentials and expiry values are preserved. Follow the database snapshot procedure in [deployment](deployment.md). Keep ingress closed during rollback and review device revocations and refresh activity since the snapshot before reopening it.

Password changes, invitations, household role templates and granular permissions are tracked as subsequent identity work.
