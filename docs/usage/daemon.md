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

Configuration also works the slskd way: `slskd.yml`, the `SLSKD_*` environment variables, ports 5030 (HTTP) and 50300 (Soulseek; slskd's 5031 HTTPS port is parsed but nothing listens on it, see below), and the `/app` volume layout. See [settings and migration](../configuration/settings-and-migration.md). slskd's SignalR hubs and its React UI are not supported: the web UI is orf's own gpui interface ([desktop and browser](desktop-and-web.md)).

## Authentication

- API keys with a role (`readonly`, `readwrite` or `administrator`) and an allowed CIDR range, as in slskd.
- JWT login for scripts; cookie sessions with a CSRF header for the web UI.
- Lockout after repeated failed logins. Only wrong credentials count: an expired or unknown session token is refused without counting against the address.
- Logging out ends the session token on the daemon, not just in the browser, and an open event stream closes when its token expires or is logged out.
- Changing what is shared (adding or removing a share root) needs the `administrator` role; so does `PATCH /settings`, which also needs a login rather than an API key. The same login-only rule covers the slskd routes that stop or restart the daemon (`DELETE` and `PUT /api/v0/application`), and those that change `/options` or the YAML file; an administrator API key gets 403 there, unlike in slskd.

## Behind a reverse proxy

The daemon sees the address of the TCP peer. Behind a reverse proxy that is the proxy, so the failed-login lockout and an API key's allowed CIDR range would both apply to the proxy, and one client could lock everybody out. List the proxies in `web.trusted_proxies` (a comma separated list or a YAML list of addresses and CIDR ranges, or `SLSKD_TRUSTED_PROXIES`); it is empty by default. Only when the TCP peer is one of them does the daemon read the client from `X-Forwarded-For` (the rightmost address that is not itself a trusted proxy) and from `X-Forwarded-Proto`: with `https` the session cookies carry the `Secure` flag. The proxy must set both headers itself, replacing what the client sent, and pass the `Host` header on: a browser opens the event stream with the session cookie only from the daemon's own host or an origin in `web.cors.allowedOrigins`.

## CORS

A page served from another origin, such as the [GitHub Pages build](desktop-and-web.md#in-the-browser), can only call the daemon when it lists that origin: `web.cors.allowedOrigins` in `slskd.yml` (or `SLSKD_CORS_ALLOWED_ORIGINS`, comma separated), for example `https://m0rf30.github.io`. Nothing is allowed by default. An origin that is listed may send credentials; `*` allows every origin but never credentials, so a page from an unlisted origin uses an API key or a bearer token. The daemon also answers Chrome's private-network preflight (`Access-Control-Allow-Private-Network`) for an origin on that list, so an HTTPS page can reach a daemon on the local network. A page served by `orfd` itself needs none of this. A cross-origin page signs in with an API key or an account's password (a bearer token), not with the session cookie.

## Relay

slskd's relay splits one instance in two: a *controller* is logged in to Soulseek, and *agents* are other instances that hold the disks (a NAS, a server in another room) and need no Soulseek connection of their own. The controller shares what its agents share, and fetches a file from an agent when a peer asks for it. `orfd` is both, and the protocol is slskd's: an `orfd` controller takes slskd agents, and an `orfd` agent connects to an slskd controller.

On the controller (`slskd.yml`, the `[daemon]` table of `orf.toml`, or the environment):

```yaml
relay:
  enabled: true
  mode: controller
  agents:
    nas:                       # the key is free; instance_name is what counts
      instance_name: nas
      secret: a-long-shared-secret-1
      cidr: 192.168.1.0/24     # optional; any address by default
web:
  authentication:
    api_keys:
      relay:
        key: an-api-key-of-at-least-16-characters
        role: readwrite
```

On the agent:

```yaml
instance_name: nas             # as the controller knows it
relay:
  enabled: true
  mode: agent
  controller:
    address: http://controller.lan:5030
    api_key: an-api-key-of-at-least-16-characters
    secret: a-long-shared-secret-1
    downloads: false           # also take the files the controller downloads
    ignore_certificate_errors: false
shares:
  directories:
    - /music
```

The environment has `SLSKD_RELAY`, `SLSKD_RELAY_MODE` and `SLSKD_RELAY_CONTROLLER_ADDRESS`, `_IGNORE_CERTIFICATE_ERRORS`, `_API_KEY`, `_SECRET` and `_DOWNLOADS`. `mode: debug` is controller and agent in one process, for testing. The settings are checked at start (the address, keys and secrets of 16 to 255 characters, an `instance_name` that is not `local`), and `GET /api/v0/options` shows them with the secrets hidden.

- **Connection.** The agent opens a SignalR WebSocket to `/hub/relay` on the controller's HTTP port, with the API key (a `readwrite` key); the controller sends a one-time challenge and the agent answers with `HMAC-SHA256(PBKDF2(secret, instance_name), challenge)`, so the secret never travels. A connection that fails or drops is tried again after 1, 3, 10, 30 and then every 60 seconds. `GET /api/v0/application` has the state (`relay.controller.state` on an agent, `relay.agents` on a controller), and `PUT` or `DELETE /api/v0/relay/agent` connects or disconnects an agent (administrator login, not an API key).
- **Shares.** On connecting, and again when its shares change, the agent scans them and uploads its share database (an SQLite file in slskd's schema) and a summary. The controller then searches, browses and lists folders for the agent's files beside its own, and `GET /api/v0/application` lists the agent under `shares.hosts`. Folder names are unique across hosts: a folder name an agent has in common with the controller's own is not shared twice. An agent shares only what is at the *public* level; folders reserved for buddies or trusted users stay unshared. The files of an agent that disconnects are not offered any more.
- **Files.** When a peer's upload of an agent's file is due, the controller asks the agent for it over the hub, the agent sends it to `POST /api/v0/relay/controller/files/{token}`, and the controller copies it to `relay/spool` in its app directory and uploads from there; the copy is deleted when the upload ends. The peer's slot is taken only once the copy is there, and a peer's upload fails with a clear reason if the agent does not answer in 30 seconds or does not have the file. With `downloads: true` an agent also takes the files the controller downloads, into its own download directory.
- **Security.** The relay routes take API keys only, and a token is good for one request (a download token for ten minutes) and only for the agent it was given to. Paths with `.` or `..` in them are refused on both sides. The controller has no HTTPS listener: for an agent beyond your LAN, put a reverse proxy with TLS in front (and set `ignore_certificate_errors` only for a certificate you made yourself).
- **Not supported.** An orf agent connects the WebSocket directly, without SignalR's negotiate request, so one cannot sit behind a proxy that rewrites that request; the controller does answer `negotiate` for slskd agents.

## Events, webhooks and scripts

Webhooks and scripts fire on slskd's event types:

- `DownloadFileComplete`, `DownloadDirectoryComplete`, `UploadFileComplete`;
- `PrivateMessageReceived`, `RoomMessageReceived`;
- client connected and disconnected.

orf adds events for streams and [automation](automation.md): `WantAdded`, `AutomationJobUpdated` (each stage change), `AutomationJobCompleted`, `AutomationJobFailed` and `AutomationJobCancelled`. The same events go out on the WebSocket stream of `/api/orf/v1`.

These scripts are slskd's: an external program the daemon starts with the event as an argument. orf also runs Rhai scripts inside the process, which can answer the event themselves; see [scripts](scripts.md).

**Editing them.** Preferences → Integrations (in the desktop and in the browser UI) edits the webhooks and scripts. Behind it are four routes of `/api/orf/v1`:

- `GET /integrations` returns what the daemon runs now (`webhooks` and `scripts`), wherever it came from: `slskd.yml`, the environment or `orf.toml`. Header values are shown as `*****`.
- `PUT /integrations` replaces them. They are saved in `[daemon.integration]` of `orf.toml`, in slskd's layout, and run after a restart (the answer is `{"restart_required": true}`). A header value sent back as `*****` keeps the value saved for the webhook and header of the same name. The daemon's rules apply: the URL starts with `http://` or `https://`, the timeout is at least 500 ms, a script has exactly one of `command` and `executable`, and event types are the ones above or `Any` (case does not matter). Hooks that `slskd.yml` defines come back after a restart if they are removed here, since only `orf.toml` is written. It needs an administrator login, not an API key.
- `GET /integrations/deliveries` returns the last delivery of each webhook that has made one: when, the event type, whether it succeeded, the HTTP status, the error and how many attempts were made. The record lives in memory, so a restart clears it.
- `POST /integrations/webhooks/test` sends a `Noop` event to a webhook (the body is a webhook as `GET /integrations` shows it) once, with its headers, timeout and certificate setting, and returns the delivery. It needs an administrator login.

The desktop's local engine raises the same events and delivers the same webhooks and scripts, from the same `[daemon.integration]` table.

## Now playing and helpers

`orfd` runs the built-in helpers that `[helpers]` of `orf.toml` enables (the now-playing sender and the leech detector) from the start, with `[now_playing]` as their source. They follow the file after a restart.

- `POST /api/orf/v1/now-playing/preview` shows what the now-playing settings find playing, sending nothing. The body is `{}` for the saved settings, or `{"now_playing": {…}}` with settings in `orf.toml`'s form to try (a `lastfm_api_key` of `*****` stands for the saved key). The answer is `{"text": "…"}`, with `null` when nothing plays. A source that fails (no player, no network, a failing command) answers 502 with its message.
- `POST /api/orf/v1/now-playing/say` says the line, made with the saved settings, in a joined room (`{"room": "…"}`, 404 when we are not in it) or to a user (`{"user": "…"}`), as the room and private message routes do. The answer is the same `{"text": …}`; `null` means nothing played and nothing was sent.

## Deployment

- **Docker**: image `ghcr.io/m0rf30/orf`, the release `orfd` on `gcr.io/distroless/cc-debian13:nonroot`, running as UID 65532 (`nonroot`). The data directory `/app` (`orf.toml`, `slskd.yml`, `orf.db`, `downloads/`) is owned by that UID, so a bind-mounted volume must be writable by 65532, not slskd's 1000. The root `Dockerfile` builds a static musl image on `scratch` from source, as UID 1000.
- **systemd**: user and system units with the same hardening as njMule's.

Back to the [documentation index](../README.md).

## Running `orfd`

`orfd` is the headless daemon (crate `orfd`, library `orf-server`). It has no UI toolkit in its dependency tree; CI and `just orfd-ui-free` check that. The desktop app can run the same daemon inside its own process, on its `orf.toml` and database: see [serving from the desktop](desktop-and-web.md#serving-the-web-ui-and-api-from-the-desktop).

```sh
SLSKD_USERNAME=admin SLSKD_PASSWORD=change-me \
ORF_USERNAME=me ORF_PASSWORD=secret orfd      # HTTP on :5030, peers on :50300
```

- **Layout.** The app directory is `SLSKD_APP_DIR`, else `/app` if it exists, else `~/.config/orf`. It holds `orf.toml`, `slskd.yml`, `orf.db` and the logs. The paths can be moved with `ORF_CONFIG` and `SLSKD_CONFIG`.
- **Settings.** The Soulseek settings come from `orf.toml` if it exists, otherwise from `slskd.yml` and the `SLSKD_*` variables (the slskd importer). The daemon's own settings (`web`: port, url base, authentication, CORS, webhooks, scripts) layer as defaults, `slskd.yml`, the `[daemon]` table of `orf.toml`, then `SLSKD_*`. Under a url base such as `/download`, `/download` redirects (308, query kept) to `/download/`, which serves the UI, and the session and CSRF cookies are scoped to `Path=/download/` so they do not reach other apps on the host.
- **APIs.** `/api/orf/v1` is the native REST and WebSocket API; its spec is `crates/orf-server/openapi.yaml`, served at `/api/orf/v1/openapi.yaml`, and `orf-api` is the typed client (it builds for wasm32). `/api/v0` is the slskd-compatible API (phases 1 and 2: session, application, options, server, searches, transfers, users, rooms, conversations, shares, files, telemetry), checked end to end with `slskd-api` 0.2.4 running Soularr's call sequence (`ORF_E2E=1 just e2e`). `/metrics` is Prometheus text.
- **Authentication.** API keys (`X-API-Key`), JWT (`POST /api/v0/session` or `/api/orf/v1/session/login`), and a session cookie with a CSRF header. Five failed logins from one address lock it out for 15 minutes. With no password set, a random one is generated and printed once on the daemon's standard error (not in the log the API serves). The default role of an API key is not administrator; set `role: administrator` where one is needed.
- **Differences from slskd.** No HTTPS listener (use a reverse proxy), shutdown, restart, options and YAML writes need an administrator login rather than an API key, no default `slskd`/`slskd` credentials, `queueLength` is 0, `/users/{u}/endpoint` and share-scan cancel are unsupported, search batches are kept in memory, the reported version is a compatibility constant, and `/options` returns a reduced subset.
- **Packaging.** `packaging/Dockerfile.release` (the published image: distroless, UID 65532, ports 5030, 5031 and 50300, data in `/app`), `Dockerfile` (the same layout built from source: static musl on scratch, UID 1000), `resources/systemd/orfd.service` (system, with `resources/sysusers.d/orfd.conf`) and `orfd.user.service` (user). Releases are bare semver tags; the workflow publishes Linux x86_64 and aarch64 tarballs with `.sha256` files, Flatpak bundles and `ghcr.io/m0rf30/orf`.
