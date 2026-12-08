# Future development roadmap

Status: planning document, 2026-12-08. This records owner priorities and proposed design decisions, not implemented features or approved API contracts. See [ROADMAP.md](../ROADMAP.md) for the existing engineering task board and JadroApp's [backend requests](https://github.com/Wxyziii/JadroApp/blob/main/docs/backend-requests.md) for current integration gaps.

## Product direction and release sequence

Build a useful private home cloud before expanding the general server administration suite. One JadroServer backend supports desktop and mobile clients; ordinary household users should have a consumer storage and entertainment experience, while authorized administrators have the management experience.

| Milestone | Scope | Exit criteria |
| --- | --- | --- |
| Personal cloud | Identity, permissions, Drive, SMB | Independent family accounts, tested private/shared storage and network shares |
| Media server | Jellyfin, media catalog, downloads, playback | Real playback and library management on the physical server |
| Family mobile | Android and iOS | Secure onboarding, Drive and Media usable by nontechnical family members |
| Desktop completion | Containers, backup, monitoring, administration, games, development, AI | Real backend integrations and verified desktop releases |
| JadroOS | Resume OS development after core Jadro platform is established | Reuse shared design and services without requiring a server connection |
| Future experiments | Unified external streaming integrations and JadroRemote | Provider-authorized compatibility, security and capacity validated before adoption |

Do not wait for every desktop administration module before starting mobile: begin mobile implementation when Drive, Media and Identity contracts are stable. Mobile compatibility spikes can happen earlier without displacing those priorities. Deliver working services on the physical host before spending time on additional visual polish. Existing users, data, mounts and backup configuration must be preserved.

## Identity, household accounts and authorization (prerequisite)

- Extend the existing operator model with server-enforced module and resource capabilities, groups, account management, and a capability discovery contract consumed by all clients. Default role templates: Owner, Administrator, Family member, Guest; individual grants and library/workspace scope are customizable. Default deny for privileged actions. Do not trust navigation visibility as an authorization boundary.
- Owner: full permitted administration. Administrator: delegated operational access. Family: own files, explicitly shared folders, allowed media libraries, optional photo backup and media requests. Guest: specifically granted folders/libraries, optionally expiring. Keep private files isolated in normal browsing; exceptional administrative access must be explicit and audited.
- Implement R10a persistent device sessions: short-lived access tokens, hashed long-lived revocable refresh tokens, rotation/reuse detection, device listing and revocation, credential storage in OS keychain/Keystore, no saved passwords, revoke on account disable/password change. See the existing frontend request for the proposed API.
- The [trusted device contract](identity-devices.md) covers the first R10a backend increment. Native client rollout, password changes, granular capabilities and invitations require separate acceptance.
- Support secure one-time invitation/QR onboarding with explicit account and device binding, expiration and revocation. Family users should stay signed into Jadro after setup, subject to revocation or required reauthentication.
- JadroIdentity should broker authorized Jellyfin access with per-user identity and library policy. Investigate supported SSO/provisioning mechanisms; do not assume third-party streaming providers accept Jadro credentials. External service authentication remains provider-controlled; do not collect third-party passwords centrally or promise permanent sessions.
- Notifications must be scoped and filtered on the server (including history, WebSocket subscriptions and mobile push). Owners/admins receive permitted infrastructure alerts; family members receive only relevant personal events (shared folder, storage quota, photo transfer status, requested media availability, followed series if opted in). Infrastructure outages should be shown as a simple connection error when family opens the app, not an unsolicited administrator alert.
- Acceptance: test permissions for each role across direct API calls, events, media playback, shares and devices; revocation must invalidate relevant access. Test that family users cannot read admin data by changing URLs or forging client requests.

## JadroDrive and network shares (immediate)

Continue issue [#3](https://github.com/Wxyziii/JadroServer/issues/3), preserving existing resumable transfers, verified downloads, file/folder copy jobs, quotas, volume isolation, previews, recycle and private/shared workspace access.

- Deploy authenticated Samba/SMB on the physical host; Windows Explorer mapped drives, Finder and Linux clients; LAN and authorized tailnet peers only, no public SMB. Support share inventory, creation/removal, volume/path selection and read/write group policies through a narrow audited administrator interface.
- Align API and SMB filesystem access, quota semantics, concurrency, path confinement, revocation and ownership. Validate concurrent writers, symlinks, cross-volume operations and quota enforcement; do not expose private directories or administrative mounts. Never reformat disks or apply blanket ownership changes to existing data.
- Finish shared workspace management through API/UI, group membership, shared workspace events, archive downloads, safe recycle management, production quota and workspace acceptance tests. Later: expanded previews, expiring share links, Syncthing folder/device/conflict management.
- Family storage: each account has private storage plus explicitly shared family folders (photos, documents, videos). Media libraries are separately permissioned; no automatic write access to library files. Test ordinary user access through both SMB and JadroApp.
- Acceptance: production tests with separate synthetic accounts and files; verify denied access, concurrent SMB/API operations, restart recovery, checksums and rollback. Do not treat disposable filesystem quota tests as proof of production quota enforcement.

## JadroMedia (immediate after/alongside Drive)

Use existing open-source services rather than writing a streaming server or BitTorrent engine from scratch.

### Local media and workload deployment

- Deploy Jellyfin with approved persistent config, media mounts, separate movies/series/music libraries, metadata, per-user library access, direct play and transcoding. Test Intel Quick Sync on the actual i5-7400 host with its integrated GPU, codec support and device permissions; measure CPU, GPU, memory and playback quality.
- Introduce narrow, host-approved networked workload templates for Jellyfin and download services. Existing rootless Docker implementation only supports restricted templates; add scoped ports, approved storage mounts, service lifecycle, secrets, restart policies, updates and multi-service Compose where needed. No arbitrary privileged containers or unrestricted host mounts. General-purpose Docker management can follow later.
- Use qBittorrent or equivalent for authorized torrent downloads. Consider Prowlarr/indexer management, Radarr/Sonarr-style organization and approved sources, including user-requested 1337x compatibility only for material authorized for downloading and distribution and only where provider terms permit. Do not design automatic acquisition of unauthorized copyrighted content. Source policies, explicit opt-in, quality preferences, quotas, queue, pause/resume/cancel, status, failures and notifications should be controlled by Jadro permissions.
- Keep staging/completed downloads and media libraries on the same verified filesystem where feasible to support safe imports/hardlinks; separate incomplete files and validate imports. Do not change existing mounts without owner approval. Workloads continue when clients disconnect; verify service recovery after restart.
- Provide a scoped JadroMedia API: catalog, search, libraries, per-user favorites/watch history, continue watching, playback session and progress, subtitles/audio, media requests/approval, administrator download and library management. Use Jellyfin's supported APIs and per-user credentials/scoped tokens; avoid exposing service admin keys to clients.
- Native player or supported Jellyfin playback handoff first. Family users can browse, watch and optionally request media without seeing torrent/indexer interfaces, containers or server directories. Optional request approval and availability notifications. Later: casting, music, authorized offline media, recommendations, release calendars and TV clients.
- Acceptance: individual household accounts, real playback on LAN/tailnet, direct play and transcoding, concurrent viewers, subtitle/audio selection, progress isolation, safe download import from authorized test sources, storage and permission checks. Official Jellyfin mobile apps can provide interim access.

### Unified subscription discovery (future, after local media)

Design a provider-neutral catalog so local Jellyfin and external subscriptions coexist without conflating discovery with playback authorization.

- Household subscription configuration, per-user preferences, region (Norway initially; configurable), unified search, availability, provider filters, metadata, artwork, watchlists, recommendations, duplicate detection and media requests. Consider Netflix, Disney+, Max/HBO, Prime Video, Apple TV, Viaplay, TV 2 Play, NRK TV, SkyShowtime and Crunchyroll; actual providers and regional availability depend on data source.
- Use Jellyfin API and licensed metadata/availability sources (e.g. TMDB with required attribution and terms; evaluate Watchmode/JustWatch under applicable plans). Verify source licenses, API quotas, availability freshness and region. Do not present a listing as proof of an active subscription.
- Prefer local media, then available household subscriptions, legitimate free providers, rental/purchase and permitted media requests. Avoid unnecessary local acquisition when a subscription already provides access.
- External playback: use supported official app/site links. Optionally investigate embedded official provider websites with platform-native browser components (WebView2, Qt WebEngine, WKWebView, Android WebView) only where playback and embedding are supported and permitted. Browser profiles are isolated per user/provider; credentials/session cookies remain protected and cannot access privileged Jadro APIs. Load browser only on demand; preserve native app performance. Fall back to official apps/browser when unsupported.
- Do not promise third-party SSO, native protected playback, synchronized external watch progress, external offline downloads or automatic provider authentication. No DRM circumvention, credential scraping or unauthorized retransmission.
- Compatibility spike only: evaluate login, supported playback, resolution, fullscreen, subtitles/audio, security and performance per provider/platform; use authorized test content and document unsupported cases.

### JadroRemote (deferred research, not a current media dependency)

Owner proposed a Discord-style screen/audio sharing experience: the server hosts an application or browser session and an authorized client receives a live view rather than downloading or extracting the original video. General-purpose remote application streaming may also support remote desktops, development and gaming. This is a future experiment, not a promise that commercial subscription content can be captured or retransmitted.

- Explore established remote streaming technologies (WebRTC, PipeWire, Sunshine/Moonlight, Selkies) for authorized workloads; evaluate direct/native playback versus remote streaming tradeoffs. Use only content and applications that permit capture and redistribution; respect protected output and provider restrictions. Do not attempt to bypass capture protections.
- Design independent, isolated user sessions with authenticated short-lived connection grants, explicit session lifetime, consent and authorization for remote input, video/audio isolation, resource limits and audit metadata. No shared cookie stores or exposure of host desktop/admin resources to family accounts.
- Measure latency, encoding overhead, bandwidth, memory, simultaneous session capacity and recovery on the actual server. Consider hardware encoding for permitted content; document resolution/quality limits. Prefer local/direct playback when practical. Restrict access to authorized LAN/tailnet peers.
- Acceptance: demonstrate authorized unprotected test media or remote applications, independent sessions, revocation, failure cleanup and permissions. Commercial provider integration requires supported mechanisms and permission; retain official playback fallback. Do not make family release depend on this experiment.

## JadroApp desktop and mobile

Desktop remains Qt 6/C++20/QML with shared JadroGlass, Jadro.UI, Jadro.Motion and Jadro.Icons. Keep a native, lightweight core and reuse networking/models, APIs, design tokens and components where practical. Avoid a desktop UI squeezed onto a phone. Use fixtures only when clearly labelled; real API integration and testing determine completion.

- Desktop immediate: role-aware navigation, account/group/permission/device management, Network Shares, shared workspace UI, Media catalog/player, administrator downloads and media requests; validate Windows/Linux packages, macOS as build environment allows.
- Mobile after stable Drive/Media/Identity: prototype Qt Android and iOS builds and rendering; reuse C++ client layer if compatible, evaluate native alternatives if required. Mobile-specific adaptive layouts, bottom navigation, touch controls, safe areas, accessibility, reduced motion/transparency and battery-friendly graphics.
- Family navigation: Home, My Files/Photos, Shared folders, Media, Profile; hide all ungranted administrative modules and never fetch their data. Owner mobile navigation can expose permitted monitoring, downloads and management. Same app/backend, different capabilities.
- Android Keystore/iOS Keychain, biometric unlock, invitation onboarding, secure persistent login, file pickers and OS share sheets, scoped storage, resumable background transfers with OS lifecycle constraints, optional offline documents, push notifications scoped to user. Photo backup with explicit permissions, duplicate detection and verified independent backup before any deletion guidance. Later: Files integration, widgets, casting/AirPlay, TV apps.
- Build/test Android APK/AAB and signed iOS app. Confirm supported macOS/Xcode and signing/distribution (e.g. TestFlight) before committing to iOS release. Test actual devices, mobile network interruption, Tailscale and LAN, background recovery, battery/GPU, permissions and playback. Do not assume desktop code automatically builds on mobile.
- Acceptance: family members can onboard once, browse and play allowed media, upload/download their own files, use shared folders, receive only appropriate notifications; owner can manage server; permission isolation across every client.

## Remaining platform development (after family milestones)

- Containers ([#4](https://github.com/Wxyziii/JadroServer/issues/4)): inventory, state, images/registries, multi-service Compose, approved mounts/networks, logs, health, updates, reservations, backups and recovery.
- Backup ([#33](https://github.com/Wxyziii/JadroServer/issues/33)): snapshot browsing, safe individual restores, durable restore jobs and progress/cancel, schedule and selection policy, verification receipts, recovery testing; independent/off-site copies where possible.
- Monitoring and identity ([#2](https://github.com/Wxyziii/JadroServer/issues/2)): telemetry across platforms, GPU metrics, events, job/grant histories, alerts, notification delivery and audit retention.
- Network and administration ([#6](https://github.com/Wxyziii/JadroServer/issues/6)): scoped service/process/log/package/network/firewall/power operations, audited terminal/SSH, Tailscale management, scheduling.
- Games ([#5](https://github.com/Wxyziii/JadroServer/issues/5)): SteamCMD, ARK SE cluster and verified character/item/creature transfers, Minecraft, Rust, CS2 and other approved templates, mods, player lists, RCON, public connectivity via approved relays and cross-host orchestration. Do not claim verified transfers without actual round-trip tests.
- Development: GitHub/repositories, remote environments, development containers, database management, builds/deployments and automation with scoped permissions.
- AI ([#7](https://github.com/Wxyziii/JadroServer/issues/7)): OpenRouter model discovery, free-only fail-closed policy, usage caps, audited structured proposals and explicit confirmation.
- Web client, virtualization, additional desktop/mobile parity as demand warrants.
- JadroOS: defer new feature development until Jadro desktop/mobile platform is stable, except critical maintenance. Reuse JadroGlass/design components where technically compatible, optional identity, Drive, Media and other services; OS remains functional offline and without JadroServer.

## Agent coordination and definition of done

Codex owns backend contracts, authorization, migrations, scoped workload execution, deployment, operational verification and CI. Claude owns native UI, shared design system, capability-aware navigation, client integration and mobile UX. Agree API schemas and fixtures before parallel development; cross-review security-sensitive changes. Do not report mock screens as shipped functionality.

For each milestone: maintain API documentation, tests (including negative permission cases), migration/rollback procedures, reported actual build/CI results, deployment revision and physical-host acceptance evidence. No destructive disk changes, exposed management endpoints, privileged arbitrary command execution or silent data migration. Distinguish proposed, implemented, merged, deployed and verified.
