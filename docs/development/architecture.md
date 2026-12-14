# Architecture

The design is based on these upstream commits (2026-12-08): soulseek-rs `955cc17`, nicotine-plus `3c6da65` (3.4.0.dev2), slskd `f373cd3`, aulos `cd63e3a`, rmpd `7247a91`, playcore `d8ddddc`, tagcore `51199cc`.

## Decisions

| Decision | Choice | Why |
|---|---|---|
| Licence | **GPL-3.0-or-later**, except `orf-api`, which is **MIT OR Apache-2.0** | tagcore is GPL-3.0-or-later, so any binary that links it is GPL. rmpd is MIT/Apache, so it links only `orf-api`. Nicotine+ has the same licence, so its logic and translations can be reused. |
| Protocol | Fork `michel/soulseek-rs` as `M0Rf30/soulseek-rs-upstream`, branch `orf`, pinned by rev. Every patch goes upstream. | The lib implements every message still in use, but it lacks hooks orf needs ([fork](soulseek-rs-fork.md)). This follows the existing `mpd_client` and Symphonia `rmpd-next` forks. |
| Lib runtime | Keep the lib's blocking actor threads and bridge them to tokio | The engine is tested end to end against soulfind. Rewrite only if the stress benchmarks show thread pressure. |
| wasm32 | The browser build is UI only, a client of `orfd` | Browsers cannot open TCP connections or accept peer connections. |
| UI | A new interface in pure gpui (gpui-ce), one codebase for desktop and wasm32. Designed first with the open-design skills; the design system is in `design/system/orf/`. | Same build approach as aulos. No HTML or JavaScript UI ships, and slskd's React UI is not supported. |
| Daemon API | An OpenAPI 3 spec is the source of truth (as in njMule). JSON over HTTP, typed events over WebSocket. | `orf-api` and the web UI come from one contract. |
| slskd compatibility | `api/v0` paths and JSON, config and env, ports and volume layout | A true drop-in ([daemon](../usage/daemon.md#slskd-compatibility)). |
| Storage | SQLite (`rusqlite` bundled, as in rmpd and aulos), plus an in-memory word index for shares | Search answers must be fast. The word index follows Nicotine+'s `words.dbn` model. |
| Streaming | A Range gateway in the daemon, plus an OpenSubsonic facade. Players don't link the Soulseek protocol. | No engine change in aulos; rmpd keeps its permissive licence; the browser build works too. |
| Library servers | Any number of OpenSubsonic servers (Navidrome, …) get a generic `startScan`; rmpd and MPD get `update`. No server-specific code, and orf builds no OpenSubsonic server of its own. | Keeps orf focused on Soulseek, and works with whatever server holds the library. |
| Shared range reader | aulos's `HttpRangeReader` moves into playcore under MIT OR Apache-2.0 | One reader for aulos and rmpd, and every rmpd HTTP stream becomes seekable. |
| Client identity | orf logs in with client minor 200, from the 200-299 block soulseek-rs reserved for it in issue #12 | The default `ClientVersion{176,1}` makes a client look like soulseek-rs. |

## Crates

```mermaid
flowchart LR
  subgraph orfws["orf workspace"]
    lib["soulseek-rs-lib fork"] --> core["orf-core engine"]
    core --> auto["orf-automation"]
    core --> srv["orf-server axum"]
    auto --> srv
    ui["orf-ui gpui-ce"] -->|"LocalBackend"| core
    ui -->|"RemoteBackend"| api["orf-api DTO + client"]
  end
  api -->|"/api/orf/v1 + WS"| srv
  compat["Soularr / Tubifarry / slskd-api"] -->|"/api/v0"| srv
  subs["Subsonic clients"] -->|"/rest"| srv
  aulos["aulos"] -->|"orf-api, /stream Range"| srv
  rmpd["rmpd"] -->|"orf-api, /stream Range"| srv
  core --> hooks["orf-hooks"]
  core --> helpers["orf-helpers"]
  hooks --> srv
  helpers --> srv
  ui -->|"LocalBackend"| hooks
  ui -->|"LocalBackend"| helpers
  hooks -->|"webhooks, scripts"| ext["HTTP endpoints, programs"]
  auto --> tagcore["tagcore"]
  auto -->|"MPD update"| rmpd
  auto -->|"startScan"| oss["OpenSubsonic servers"]
  lib <-->|"TCP"| net["Soulseek server and peers"]
```

| Crate | Role | Targets |
|---|---|---|
| `orf-core` | The engine: wraps the lib, keeps the state, the store, the share index, upload policy and NAT handling, runs the importers and publishes events. Never depends on a UI crate; CI greps `cargo tree -p orf-core`, as aulos does. | native |
| `orf-automation` | Wants, ranking, the pipeline and library hooks | native |
| `orf-hooks` | slskd's events, webhooks and external scripts: the event bus, the payloads, delivery with the last delivery of each webhook, and the `integration` settings both ways. `orfd` and the desktop's local engine each run it. | native |
| `orf-helpers` | The built-in helpers that run beside the engine: now playing (MPRIS, ListenBrainz, Last.fm, Libre.fm or a command), the now-playing sender and the leech detector. The chat filters (anti-shout, spam filter, multipaste) are in `orf-core`; auto-browse is in the UI. | native |
| `orf-script` | The script runtime: sandboxed Rhai scripts that react to engine events. The process supplies a `Host` for what scripts may do; `orfd` and the desktop's local engine each run it. Never depends on a UI crate. | native |
| `orf-server` | axum 0.8 routes for every [daemon](../usage/daemon.md#routes) path, auth, and the embedded web UI (`rust-embed`). `bootstrap` loads the settings and runs the daemon: `run` for `orfd` (signals end it), `Embedded` for the desktop (the caller ends it, with a per-run API key for the window). | native |
| `orf-api` | serde DTOs generated from the OpenAPI spec, plus a typed async client (HTTP and WebSocket). MIT OR Apache-2.0. | native, wasm32 |
| `orf-ui` | gpui-ce views behind a `Backend` trait. `LocalBackend` runs `orf-core` in-process (native only); `RemoteBackend` goes through `orf-api` (native and wasm32); a desktop that serves the API and web UI attaches its window to its own server through it (`Backend::served`). | native, wasm32 |
| `orf-web` | The browser entry point: `orf_ui::run_web()`, the trunk config and `index.html`. `just web` builds it; `orfd` embeds the output. | wasm32 |
| `orf` (bin) | Desktop app plus CLI subcommands (`search`, `get`, `browse`, `import`, …, like soulseek-rs). With the `gui` feature it also links `orf-server`, to serve the API and web UI from the desktop's engine: the daemon runs in the process and the window attaches to it, so `LocalBackend` is not used then. | native |
| `orfd` (bin) | Headless daemon; no gpui or wgpu in its dependency tree | native |

## Engine

- **Bridge**: the lib's `Client` runs on its own threads. Commands go through `spawn_blocking`, and events fan out on a `tokio::sync::broadcast` of `EngineEvent`. Reconnecting with capped backoff is done here, as in the soulseek-rs daemon.
- **Store** (SQLite with migrations):
  - transfers, with slskd's state flags;
  - searches and responses, with retention;
  - private and room messages, and events;
  - users: buddies, notes, trusted, notify, prioritized, last seen;
  - bans, ignores and IP lists, and the wishlist;
  - shared files (path, size, mtime, attributes) and automation jobs.
- **Shares**:
  - Scans are incremental (mtime and size diff), plus a `notify` watcher.
  - Attributes (bitrate, duration, sample rate, bit depth) come from `tagcore::file::AudioProperties` for every format Symphonia reads. The lib's own probe covers only mp3 and flac.
  - An in-memory word index answers searches.
  - Each share is public, buddy-only or trusted.
- **Transfers**:
  - Downloads: queue, folder downloads, auto-retry, download filters (Nicotine+ defaults), username subfolders and destination templates, an incomplete directory, after-finish actions, and auto-clear.
  - Uploads: slots and the upload policy.
  - Primary and alternative speed limits.
- **Network**:
  - Listen port or port range.
  - UPnP-IGD and NAT-PMP, ported from soulseek-rs's `port_mapping` (`igd-next` 0.18), plus a port check.
  - Geo-block on a DB-IP Lite mmdb (CC BY 4.0) read with `maxminddb`.

## Workspace conventions

Copied from aulos, emporio, sonda and njMule:

- **Workspace**: resolver 3 and edition 2024, with one set of pins in `[workspace.dependencies]`.
- **gpui pins**: `gpui = { package = "gpui-ce", version = "0.3.0" }`, plus the `[patch.crates-io]` `gpui_ce_wgpu` rev that aulos uses.
- **Release profile** from aulos: fat LTO and `opt-level = "s"`, with hot crates at `opt-level = 3`.
- **wasm32 setup** from aulos:
  - trunk;
  - `getrandom` `wasm_js` pins;
  - `-zstack-size`;
  - `tracing-web`;
  - `CARGO_PROFILE_RELEASE_STRIP=false`, which wasm-bindgen needs.
- **Lints**: njMule's engine lints (`unwrap_used`, `expect_used`, `panic` and `indexing_slicing` denied) in `orf-core`, `orf-server` and `orf-automation`.
- **Repo tooling**: `deny.toml` with a git allow-list, a `justfile`, fluent `i18n/<lang>/orf.ftl`, and SPDX headers.

Back to the [documentation index](../README.md).
