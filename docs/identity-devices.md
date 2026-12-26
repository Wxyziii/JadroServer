# Trusted native devices

A native client opts in by adding `"device":{"name":"My PC"}` to `POST /v1/session`. The name is trimmed, must fit in 96 UTF-8 bytes, and cannot contain control characters after trimming. The response includes the bearer `token`, its eight-hour lifetime, the `device_id`, a `refresh_token` and its 180-day lifetime. The server allows up to 32 active devices per operator and returns 409 when the limit is reached. Browser sign-in and native sign-in without a device retain the existing 180-day session.

Send the refresh token as JSON to `POST /v1/session/refresh` over HTTPS. The request uses neither a cookie nor an Origin header. Success returns the same device ID, a new access token and a new refresh token. Each successful refresh resets the refresh expiry to 180 days and invalidates the previous access token. A 401 indicates an unusable credential. A rotated refresh credential presented again revokes its whole device, including the latest access token. Refresh serially per device, including across processes. A lost refresh response can require signing in again.

Keep the refresh token in the OS credential store and replace it after each refresh. Keep passwords out of persistent storage. Renew before the access token expires, then reconnect live WebSockets using the fresh bearer. WebSockets retain the existing authorization recheck on events and at most every five idle seconds. There is no new WebSocket event or Protobuf message.

`GET /v1/devices` lists active devices owned by the operator. Administrators can list all active devices. Results include IDs, names and Unix timestamps, without credential material. `DELETE /v1/devices/{id}` revokes a device and returns 404 for a missing or unauthorized device. A device bearer used with `DELETE /v1/session` signs out that device. Disabling an operator revokes all their devices and sessions. Account grants and roles are unchanged by trusted-device enrollment.

Core stores digests for active and consumed refresh tokens. Rotation, reuse detection, and audit updates commit together. Active and consumed credentials are removed when a device is revoked or expires. Audit rows record device IDs for creation, refresh, reuse and explicit revocation.

See the [OpenAPI contract](openapi.json) and [deterministic fixtures](fixtures.json). Migration 0010 adds trusted-device tables and a nullable session reference. Existing credentials and expiry values are preserved. Follow the database snapshot procedure in [deployment](deployment.md). Keep ingress closed during rollback and review device revocations and refresh activity since the snapshot before reopening it.

## Account management

Administrators can list accounts with `GET /v1/operators`. Use `next_after` as the next page's `after` parameter. A non-null `disabled_at` is a Unix timestamp. `GET /v1/operators/{id}/machines` lists the account's explicit machine assignments.

An operator can change their own password with `PUT /v1/operators/me/password` and a JSON object with `current_password` and `new_password`. An authenticated operator session and the current password are required. The new password must differ and be 12 to 256 UTF-8 bytes. A successful 204 invalidates all the account's sessions and trusted devices. Clear local credentials and return to sign-in. Existing WebSockets detect the revocation on their next authorization check. Core audits the self-service change.

## Device invitations

An operator can issue an invitation for their own account with `POST /v1/device-invitations` and `{"name":"New phone"}`. The response contains the invitation ID, one-time secret and expiration. At most eight invitations are active per operator. An invitation expires within ten minutes or when the issuing session expires, whichever comes first. Signing out, refreshing the issuing device session, changing the password or disabling the account also invalidates its pending invitations. An operator can revoke a pending invitation for their account with `DELETE /v1/device-invitations/{id}`.

A native client sends `{"invitation_token":"..."}` to `POST /v1/device-invitations/redeem` over the same trusted HTTPS connection without an Origin header or cookie. Keep the secret out of URLs, networking logs and analytics. The successful response has the same shape as a trusted sign-in. A consumed, revoked or expired invitation returns 401. A full device list returns 409 and leaves the invitation available until it expires. Requests never choose or replace the account bound to an invitation. Migration 0011 stores invitation digests and ties pending invitations to their issuing sessions.

## Family account isolation

Create a household member with `POST /v1/operators`, `"role":"member"`, and `"account_template":"family"`. Their private Drive and explicitly shared workspaces use the existing workspace and volume policies. The server rejects infrastructure assignment and denies direct access to machine telemetry, infrastructure notifications, jobs and workload administration. Existing accounts keep their current grants. Migration 0012 leaves the account template unset on existing rows.

Clients can call `GET /v1/identity/capabilities` to decide which modules to show. The reported templates are the bootstrap owner, legacy administrator, legacy operator, and family member. Media reports unavailable until a provider is integrated. Individual resource authorization still applies.

Guest and delegated administrator templates, granular overrides and Media library permissions remain subsequent identity work.

## Managed groups

Administrators can list and create managed groups at /v1/groups, and rename, replace membership or delete a group at /v1/groups/{id}. Pass next_after as after to continue a list. Names are unique with SQLite ASCII case folding. Member IDs must identify active operators. A membership update replaces the complete roster when members is present and preserves it when omitted. An invalid member rolls back the entire update, including a rename. Core audits every successful mutation. These group records are available for new authorization integrations. Existing host-managed workspace groups retain their current permissions.

## Effective account profile

GET /v1/account returns the caller's identity, account type, effective module capabilities and managed group IDs. Legacy member accounts report operator so their assigned machine access remains distinguishable from household accounts. Until display names are editable, display_name equals username. Bootstrap administration reports owner and has no operator group or personal Drive access. A machine grant alone receives 403. Lists and content endpoints still enforce their resource policies. Media authorization is absent until a provider is configured.

## Drive module permission

Administrators can read or set an active operator's Drive access at /v1/operators/{id}/permissions/drive. PUT accepts the enabled boolean and returns 204. Existing accounts default to enabled. Disabling denies private and shared requests, removes their Drive capabilities, prevents background jobs from entering publication at the next checkpoint, and closes existing Drive event streams on their next authorization check. An operation already publishing may finish. Re-enabling restores entry subject to the current volume and workspace policies. Other account modules and session credentials are unaffected. Core audits both changes.

## Game servers for other accounts

Everything under /v1/games is for administrators, except /v1/games/mine. An administrator gives an account single game servers and ARK maps at /v1/operators/{id}/permissions/games. PUT replaces the whole list, returns 204 and is audited as operator.games_changed. If one entry doesn't fit, nothing changes. Any active account can be given servers, apart from administrators, who have them all.

- **view:** the server's state, players, addresses, join password and join code.
- **operate:** also start, stop and restart. Force stop, updates, settings, files, the console and backups stay with administrators.

An account with at least one server reports the games.assigned capability. GET /v1/games/mine lists its servers from a fixed set of fields, so data added for administrators later isn't shown by itself. A server someone wasn't given answers 404. /v1/games/mine/events says that something changed, never what, and follows changed rights within five seconds. Rights are kept while an account is disabled or a server is removed, and count again when it is brought back.
