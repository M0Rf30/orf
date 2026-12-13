<div align="center">

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="design/logo/orf-wordmark-dark.svg">
  <img src="design/logo/orf-wordmark-light.svg" width="200" alt="orf">
</picture>

**A Soulseek client, daemon and streamer**

*orf: goes down to the underground, comes back with the music, never looks back.*

A desktop client on par with Nicotine+, an slskd-compatible daemon with a web UI, a pipeline that downloads what you want into your library, and Soulseek files that play like a stream in aulos, rmpd or any Subsonic app. One Rust project.

[![License: GPL v3](https://img.shields.io/badge/License-GPLv3-blue.svg)](docs/development/architecture.md#decisions)
[![Status: early](https://img.shields.io/badge/status-early-orange)](docs/development/roadmap.md)
[![Ko-fi](https://img.shields.io/badge/Ko--fi-Support%20Me-ff5e5b?logo=ko-fi&logoColor=white)](https://ko-fi.com/W7W61U8IUL)

[Features](#features) ·
[Status](#status) ·
[Documentation](#documentation) ·
[Support](#contributing-support-license)

</div>

---

orf is a Soulseek client for Linux and the browser. It is written in Rust on [gpui-ce](https://github.com/gpui-ce/gpui-ce) and [soulseek-rs-lib](https://github.com/michel/soulseek-rs).

- The desktop app does everything Nicotine+ does.
- `orfd` runs the same engine without a window, as a drop-in replacement for slskd. It serves the same interface compiled to WebAssembly, and the desktop app can serve it too from its own engine ([desktop and browser](docs/usage/desktop-and-web.md#serving-the-web-ui-and-api-from-the-desktop)).
- Downloads can go on their own from a wanted list to a tagged library that rmpd and your OpenSubsonic server pick up.
- Any file on the network can play before its download finishes.

The name is a pet form of *Orfeo* (Orpheus), the musician who went down to the underworld to look for a soul.

## Features

- Search, wishlist, transfers with queues and speed limits, shares, browsing, chat rooms, private messages, buddies and interests, all on par with Nicotine+ ([desktop and browser](docs/usage/desktop-and-web.md), [parity matrix](docs/development/roadmap.md#parity-matrix))
- One gpui-ce interface for the desktop and the browser (WebAssembly) ([desktop and browser](docs/usage/desktop-and-web.md))
- `orfd`, a headless daemon that speaks slskd's `api/v0` and reads slskd's config and Docker layout, so Soularr, Tubifarry and slskd-api keep working ([daemon](docs/usage/daemon.md))
- Play any Soulseek file as a stream, with seeking, in aulos, rmpd or any Subsonic app ([streaming](docs/usage/streaming.md))
- Automated pipeline: wanted list → search → download → verify → tag → import → library scan, using tagcore, rmpd and OpenSubsonic ([automation](docs/usage/automation.md))
- Settings and queues imported from Nicotine+ and slskd ([settings and migration](docs/configuration/settings-and-migration.md))

## Status

orf is early; the 0.1 releases are on [GitHub](https://github.com/M0Rf30/orf/releases) (Linux tarballs, Flatpak bundles and the `ghcr.io/m0rf30/orf` image). The engine (`orf-core`), the desktop window, the `orfd` daemon and a command line exist, with `orf login`, `orf search <query>`, `orf get <user> <path>`, `orf browse <user>`, `orf share add|remove|list|rescan`, `orf serve`, and `orf buddy add|remove|list|note|trust`, `orf ban|unban|ignore|unignore` and `orf ip-block add|remove|list` for the social lists; `orf want add|list|rm|enable|disable|jobs|search-release|search-artist` for [automation](docs/usage/automation.md#from-the-command-line); the rest of the feature list is still ahead. The [roadmap](docs/development/roadmap.md) has the milestones and the risks; the interface design is in [`design/`](design/system/orf/DESIGN.md).

```sh
export ORF_USERNAME=me ORF_PASSWORD=secret   # or orf.toml in the XDG config directory
orf search "some words" --timeout 10 --json  # one JSON object per hit
orf get someuser 'share\Album\01 Song.flac' --dir ~/Music/incoming
orf share add ~/Music --name music --level buddy   # share a folder (public, buddy or trusted)
orf serve                                          # log in and serve uploads until interrupted
orf buddy add friend --trusted --note "from IRC"   # edit the lists; a running serve reads them at SIGHUP
```

`orf` with no command opens the desktop window (a gpui-ce interface over the same in-process engine; build with `--no-default-features` for the command line only). The window has the Search, Downloads and Uploads, Browse Shares, User Info, Chat Rooms and Private Chat, Buddies, Interests, Wishlist, Preferences, Log and Statistics screens; Streams is a placeholder until its milestone. A second `orf` launch hands its `slsk://` links to the open window (it browses the user and picks the folder or file the link names) and exits; the desktop file claims the scheme. On Linux the window has a tray icon (a StatusNotifierItem: connection and transfers in the tooltip, a menu with Show/Hide, Connect, Hold uploads, Downloads, Private chat, Preferences and Quit) and can close or start hidden into it, and desktop notifications (finished downloads and uploads, private messages, room mentions, buddies coming online, automation jobs, share scans) appear while the window is not in front; both are set in Preferences, User interface. `resources/ has the desktop file, AppStream metadata, icons and systemd units. A download can be paused and resumed from the partial file it left; the transfer lists survive a restart, and the downloads that were not over start again when the session is up. Uploads cannot be paused one by one: *Hold uploads* stops the queue from starting new ones.

`login`, `search`, `get` and `browse` leave the shared folders alone, so they start as fast as the server answers; pass `--share` to scan and announce them for the length of the command. `serve` always shares.

Exit codes: 0 ok, 1 failure, 2 usage or settings, 3 server unreachable, 4 nothing found, 5 timeout, 6 transfer failed, 7 session lost, 8 login refused, 130 interrupted. The settings are described in [settings and migration](docs/configuration/settings-and-migration.md).

`orfd` is the headless daemon: a native REST and WebSocket API (`/api/orf/v1`, spec in `crates/orf-server/openapi.yaml`) and a slskd-compatible `/api/v0` that Soularr and other slskd clients can use; see [daemon](docs/usage/daemon.md).

To build and test: `just lint`, `just test`, `just deny`. `ORF_E2E=1 just e2e` runs `orf` against a local [soulfind](https://github.com/soulfind-dev/soulfind) server and a Nicotine+ `--headless` peer; it needs an LDC D toolchain and `dub` to build soulfind, and `nicotine` (or `NICOTINE_BIN`) installed (its Python also runs `crates/orf/tests/nicotine_driver.py`, which drives Nicotine+ through pynicotine), and never touches the real network.

## Documentation

The full page index is [docs/README.md](docs/README.md).

| Section | Contents |
|---|---|
| [Usage](docs/usage/desktop-and-web.md) | [Desktop and browser](docs/usage/desktop-and-web.md), [daemon and slskd replacement](docs/usage/daemon.md), [streaming](docs/usage/streaming.md), [automation](docs/usage/automation.md) |
| [Configuration](docs/configuration/settings-and-migration.md) | [Settings and migration](docs/configuration/settings-and-migration.md) |
| [Development](docs/development/architecture.md) | [Architecture](docs/development/architecture.md), [soulseek-rs fork](docs/development/soulseek-rs-fork.md), [changes in other repos](docs/development/ecosystem.md), [roadmap](docs/development/roadmap.md) |

## Contributing, support, license

- Support the project on [Ko-fi](https://ko-fi.com/W7W61U8IUL)
- License: GPL-3.0-or-later; the `orf-api` crate is MIT OR Apache-2.0 so permissively licensed projects such as rmpd can link it ([why](docs/development/architecture.md#decisions))
