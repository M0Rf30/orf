# Daemon and slskd replacement

This page describes planned behaviour; progress is tracked in the [roadmap](../development/roadmap.md).

`orfd` runs the orf engine with no window. Its dependency tree has no gpui or wgpu, and it is built as a static musl binary for Docker. It is meant to replace slskd without changes on the client side: swap the image, keep the volumes and environment variables.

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
- Lockout after repeated failed logins.

## CORS

A page served from another origin, such as the [GitHub Pages build](desktop-and-web.md#in-the-browser), can only call the daemon when it lists that origin: `web.cors.allowedOrigins` in `slskd.yml` (or `SLSKD_CORS_ALLOWED_ORIGINS`, comma separated), for example `https://m0rf30.github.io`. Nothing is allowed by default. The daemon also answers Chrome's private-network preflight (`Access-Control-Allow-Private-Network`) for an origin on that list, so an HTTPS page can reach a daemon on the local network. A page served by `orfd` itself needs none of this. A cross-origin page signs in with an API key or an account's password (a bearer token), not with the session cookie.

## Events, webhooks and scripts

Webhooks and scripts fire on slskd's event types:

- `DownloadFileComplete`, `DownloadDirectoryComplete`, `UploadFileComplete`;
- `PrivateMessageReceived`, `RoomMessageReceived`;
- client connected and disconnected.

orf adds events for streams and [automation](automation.md) jobs. The same events go out on the WebSocket stream of `/api/orf/v1`.

## Deployment

- **Docker**: image `ghcr.io/m0rf30/orf`, a static musl binary on `scratch`, running as UID 1000.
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
- **Authentication.** API keys (`X-API-Key`), JWT (`POST /api/v0/session` or `/api/orf/v1/session/login`), and a session cookie with a CSRF header. Five failed logins from one address lock it out for 15 minutes. With no password set, a random one is generated and logged once. The default role of an API key is not administrator; set `role: administrator` where one is needed.
- **Differences from slskd.** No HTTPS listener (use a reverse proxy), no relay, no default `slskd`/`slskd` credentials, `queueLength` is 0, `/users/{u}/endpoint` and share-scan cancel are unsupported, search batches are kept in memory, the reported version is a compatibility constant, and `/options` returns a reduced subset.
- **Packaging.** `Dockerfile` (static musl on scratch, UID 1000, ports 5030, 5031 and 50300, data in `/app`), `resources/systemd/orfd.service` (system, with `resources/sysusers.d/orfd.conf`) and `orfd.user.service` (user). Releases are bare semver tags; the workflow publishes Linux x86_64 and aarch64 tarballs with `.sha256` files, Flatpak bundles and `ghcr.io/m0rf30/orf`.
