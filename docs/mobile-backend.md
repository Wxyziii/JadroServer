# Mobile backend integration

Use [OpenAPI](openapi.json) for payloads and [deterministic fixtures](fixtures.json) for client tests. Use the account capabilities returned by GET /v1/account to enable optional features. Preserve the chosen HTTPS origin and trust configuration with the account. A household installation may use its local CA. Validate both the CA and server identity before sending credentials or loading media, including on reconnect.

## Onboarding and device recovery

- Use a [trusted native device session](identity-devices.md). Keep refresh tokens in the iOS Keychain or Android Keystore-backed credential storage. Persist the replacement token before releasing the refresh lock. Serialize refreshes across foreground and background work so they cannot replay a consumed token.
- Redeem one-time device invitations over the trusted connection. If the app uses a QR code, bind it to the intended origin and keep the invitation secret out of URLs, logs, analytics and backups. Keep certificate trust and the user's confirmation of the destination in the onboarding flow.
- An expired or revoked refresh credential requires sign-in. A network timeout after refresh can leave a device with a consumed credential. Recover through sign-in instead of repeatedly sending the old refresh token. Halt pending transfers and reconnect live sessions only after authorization is restored.
- Key cached files, uploads, catalogue cursors and playback positions by server and account. On Drive or Media permission loss, remove the affected views, cancel background work and avoid presenting cached content as currently accessible.

## Camera uploads and Photos

- Use the [Drive upload workflow](frontend.md), with the selected volume header on each request. Persist the upload ID, destination, file fingerprint and server-confirmed offset. After app termination or a network interruption, query the upload before sending more bytes. A local source that has changed needs a new upload. Keep a pending upload separate from a published file until the server accepts completion.
- Use SHA-256 verification at completion. Keep the original photo bytes and capture metadata when uploading. Avoid stripping EXIF in client-side conversion unless the user opts into conversion.
- Discover saved library folders and read the server catalogue. Use the API's capture ordering and opaque photo IDs. Fetch previews through the Drive thumbnail route and select the returned volume. A missing capture offset leaves the UTC capture time unknown. Show HEIC, favorites and albums only when advertised.
- When photos.changes is advertised, capture a change cursor before bootstrapping from the catalogue. Replay it afterward and continue polling after reconnect. Apply removals, refresh affected album views, and rebuild from the server catalogue if a reset is requested. Treat a modified-time pagination cursor as distinct from a synchronization cursor.
- Use operating-system background execution and retry budgets. Test Wi-Fi to cellular transitions, app suspension during an upload, and denied or partial access to the device photo library. Background camera roll uploads and native iPhone Files and macOS Finder acceptance still require client testing.

## Media on mobile

- Use the authenticated [playback contract](media.md). Keep the bearer on each player request, including HEAD, ranges and reconnects. Treat the stream URL as relative to Core. Refresh authorization through the device session without exposing provider configuration.
- Use Direct Play range seeking where the device supports the source. Start a replacement session with a timestamp for converted streams. Display the decoded dimensions. The requested transcode height is an upper bound. Handle subtitle burn-in and alternate audio by selecting the tracks exposed for the chosen source.
- Record progress through the existing media endpoint and cancel sessions when playback ends. Test direct playback, converted playback and seeking on physical devices. Verify interruption and recovery over the LAN and authorized private remote access. Client acceptance and network-specific behavior remain separate from server-side acceptance.
