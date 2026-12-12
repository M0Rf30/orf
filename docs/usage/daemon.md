# Daemon and slskd replacement

`orfd` runs the orf engine with no window. Its dependency tree has no gpui or wgpu, and the release image packs its glibc build on distroless. It replaces to replace slskd without changes on the client side: swap the image, keep the volumes and environment variables.

## Routes

| Path | What it serves |
|---|---|
| `/` | The [web UI](desktop-and-web.md#in-the-browser) |
| `/api/orf/v1` | orf's own API: JSON over HTTP, typed events over WebSocket, spec at `/api/orf/v1/openapi.yaml` |
| `/api/v0` | slskd-compatible API (below) |
| `/rest` | OpenSubsonic facade over Soulseek ([streaming](streaming.md#subsonic-apps)) |
| `/stream/{id}` | HTTP Range gateway for progressive playback ([streaming](streaming.md)) |
| `/metrics` | Prometheus |

## slskd compatibility

The routes, JSON field names and enum values match slskd at commit `f373cd3`. They are added in two phases:

1. **The calls Soularr makes**, found by grepping `soularr.py`:
   - `application/version`;
   - `searches`: create, state, responses and delete;
   - `transfers/downloads/{user}`: enqueue and list;
   - `transfers/downloads/{user}/{id}`: read and cancel;
   - `transfers/downloads/all/completed`: clear;
   - `users/{user}/directory`;
   - plus `session` (JWT login) and the `X-API-Key` header.
2. **The other controllers** that slskd-api wraps: conversations, rooms, shares, files (base64 paths), options/yaml, events, logs, server and telemetry.

Configuration also works the slskd way: `slskd.yml`, the `SLSKD_*` environment variables, ports 5030 (HTTP), 5031 (HTTPS) and 50300 (Soulseek), and the `/app` volume layout. See [settings and migration](../configuration/settings-and-migration.md). slskd's SignalR hubs and its React UI are not supported: the web UI is orf's own gpui interface ([desktop and browser](desktop-and-web.md)).

## Authentication

- API keys with a role (`readonly`, `readwrite` or `administrator`) and an allowed CIDR range, as in slskd.
- JWT login for scripts; cookie sessions with a CSRF header for the web UI.
- Lockout after repeated failed logins. Only wrong credentials count: an expired or unknown session token is refused without counting against the address.
- Logging out ends the session token on the daemon, not just in the browser, and an open event stream closes when its token expires or is logged out.
- Changing what is shared (adding or removing a share root) needs the `administrator` role; so does `PATCH /settings`, which also needs a login rather than an API key.

## Behind a reverse proxy

The daemon sees the address of the TCP peer. Behind a reverse proxy that is the proxy, so the failed-login lockout and an API key's allowed CIDR range would both apply to the proxy, and one client could lock everybody out. List the proxies in `web.trusted_proxies` (a comma separated list or a YAML list of addresses and CIDR ranges, or `SLSKD_TRUSTED_PROXIES`); it is empty by default. Only when the TCP peer is one of them does the daemon read the client from `X-Forwarded-For` (the rightmost address that is not itself a trusted proxy) and from `X-Forwarded-Proto`: with `https` the session cookies carry the `Secure` flag. The proxy must set both headers itself, replacing what the client sent, and pass the `Host` header on: a browser opens the event stream with the session cookie only from the daemon's own host or an origin in `web.cors.allowedOrigins`.

## CORS

A page served from another origin, such as the [GitHub Pages build](desktop-and-web.md#in-the-browser), can only call the daemon when it lists that origin: `web.cors.allowedOrigins` in `slskd.yml` (or `SLSKD_CORS_ALLOWED_ORIGINS`, comma separated), for example `https://m0rf30.github.io`. Nothing is allowed by default. An origin that is listed may send credentials; `*` allows every origin but never credentials, so a page from an unlisted origin uses an API key or a bearer token. The daemon also answers Chrome's private-network preflight (`Access-Control-Allow-Private-Network`) for an origin on that list, so an HTTPS page can reach a daemon on the local network. A page served by `orfd` itself needs none of this. A cross-origin page signs in with an API key or an account's password (a bearer token), not with the session cookie.

## Events, webhooks and scripts

Webhooks and scripts fire on slskd's event types:

- `DownloadFileComplete`, `DownloadDirectoryComplete`, `UploadFileComplete`;
- `PrivateMessageReceived`, `RoomMessageReceived`;
- client connected and disconnected.

orf adds events for streams and [automation](automation.md): `WantAdded`, `AutomationJobUpdated` (each stage change), `AutomationJobCompleted` and `AutomationJobFailed`. The same events go out on the WebSocket stream of `/api/orf/v1`.

## Deployment

- **Docker**: image `ghcr.io/m0rf30/orf`, the release `orfd` on `gcr.io/distroless/cc-debian13:nonroot`, running as UID 65532 (`nonroot`). The data directory `/app` (`orf.toml`, `slskd.yml`, `orf.db`, `downloads/`) is owned by that UID, so a bind-mounted volume must be writable by 65532, not slskd's 1000. The root `Dockerfile` builds a static musl image on `scratch` from source, as UID 1000.
- **systemd**: user and system units with the same hardening as njMule's.

Back to the [documentation index](../README.md).

## Running `orfd`

`orfd` is the headless daemon (crate `orfd`, library `orf-server`). It has no UI toolkit in its dependency tree; CI and `just orfd-ui-free` check that.

```sh
SLSKD_USERNAME=admin SLSKD_PASSWORD=change-me \
ORF_USERNAME=me ORF_PASSWORD=secret orfd      # HTTP on :5030, peers on :50300
```

- **Layout.** The app directory is `SLSKD_APP_DIR`, else `/app` if it exists, else `~/.config/orf`. It holds `orf.toml`, `slskd.yml`, `orf.db` and the logs. The paths can be moved with `ORF_CONFIG` and `SLSKD_CONFIG`.
- **Settings.** The Soulseek settings come from `orf.toml` if it exists, otherwise from `slskd.yml` and the `SLSKD_*` variables (the slskd importer). The daemon's own settings (`web`: port, url base, authentication, CORS, webhooks, scripts) layer as defaults, `slskd.yml`, the `[daemon]` table of `orf.toml`, then `SLSKD_*`.
- **APIs.** `/api/orf/v1` is the native REST and WebSocket API; its spec is `crates/orf-server/openapi.yaml`, served at `/api/orf/v1/openapi.yaml`, and `orf-api` is the typed client (it builds for wasm32). `/api/v0` is the slskd-compatible API (phases 1 and 2: session, application, options, server, searches, transfers, users, rooms, conversations, shares, files, telemetry), checked end to end with `slskd-api` 0.2.4 running Soularr's call sequence (`ORF_E2E=1 just e2e`). `/metrics` is Prometheus text.
- **Authentication.** API keys (`X-API-Key`), JWT (`POST /api/v0/session` or `/api/orf/v1/session/login`), and a session cookie with a CSRF header. Five failed logins from one address lock it out for 15 minutes. With no password set, a random one is generated and printed once on the daemon's standard error (not in the log the API serves). The default role of an API key is not administrator; set `role: administrator` where one is needed.
- **Differences from slskd.** No HTTPS listener (use a reverse proxy), no relay, no default `slskd`/`slskd` credentials, `queueLength` is 0, `/users/{u}/endpoint` and share-scan cancel are unsupported, search batches are kept in memory, the reported version is a compatibility constant, and `/options` returns a reduced subset.
- **Packaging.** `packaging/Dockerfile.release` (the published image: distroless, UID 65532, ports 5030, 5031 and 50300, data in `/app`), `Dockerfile` (the same layout built from source: static musl on scratch, UID 1000), `resources/systemd/orfd.service` (system, with `resources/sysusers.d/orfd.conf`) and `orfd.user.service` (user). Releases are bare semver tags; the workflow publishes Linux x86_64 and aarch64 tarballs with `.sha256` files, Flatpak bundles and `ghcr.io/m0rf30/orf`.
