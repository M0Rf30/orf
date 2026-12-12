# Changes in other repos

| Repo | Change |
|---|---|
| soulseek-rs (fork) | Every patch in the [fork list](soulseek-rs-fork.md), each sent upstream; client minors 200-299 reserved for orf in issue #12 |
| playcore | New `range::RangeReader`: aulos's `HttpRangeReader` moved into playcore over a small fetcher trait, plus a hint that skips the end-of-file tag read. New decode-verify helper for [automation](../usage/automation.md). |
| tagcore | New `naming` module (template → relative path, Picard variable names). Check that `file::AudioProperties` is cheap enough to run on every shared file; if not, add a header-only variant. |
| rmpd | Seekable HTTP input built on playcore's `RangeReader`; `slsk` input plugin; `soulseek` music source; optional `orf-api` dependency behind a feature |
| aulos | `ProviderType::Soulseek` and `provider/soulseek.rs`; switch to playcore's `RangeReader`, with the hint flag on `TrackSource::HttpStream` |
| opensubsonic-rs | Add `Serialize` to the `data/` types if they lack it, so the `/rest` facade can reuse them |
| flatpak, PKGBUILD | `io.github.m0rf30.orf` in the M0Rf30 Flatpak repository; `orf-bin` PKGBUILD |

## Where each hook goes

- **aulos**
  - Sources implement `MusicProvider` in `crates/aulos-core/src/provider/mod.rs`. `ProviderType` is currently `Local | Mpd | Subsonic`.
  - Playback goes through `TrackSource::HttpStream { url, accept_invalid_certs, format_hint }`. That type is defined in `library/mod.rs`; the `player/engine/engine.rs` engine opens it with `HttpRangeReader`.
  - The reader lives in `player/http_range_reader.rs`. It is GPL-3.0-only and its author relicenses it into playcore under MIT OR Apache-2.0 (approved). aulos then depends on the playcore copy.
- **rmpd**
  - URI inputs are `InputPlugin`s, listed in the `INPUT_PLUGINS` table in `rmpd-stream/src/input.rs`. A `slsk` entry there also shows up in `urlhandlers`.
  - The current HTTP input cannot seek: `HttpSource::is_seekable()` returns `false` (`rmpd-stream/src/lib.rs`).
  - Music sources implement `MusicSource` (`rmpd-plugin/src/source.rs`) and register in `rmpd-source/src/registry.rs`, next to `subsonic`.
- **playcore**
  - Today it has `ReadSeekSource` and `StreamSource`, but nothing for a file that is still growing.
  - The new reader must report the size from the search result as `byte_len`, and block reads and seeks past the downloaded data.
- **Library scans** need no changes in other repos:
  - rmpd gets an MPD `update` through the `mpd_client` fork that aulos already pins. rmpd's `/rmpd/rpc` Mopidy-compatible API is an alternative.
  - Every configured OpenSubsonic server (Navidrome, …) gets `startScan` through `opensubsonic-rs` (`api/scanning`), using only the standard API.

Back to the [documentation index](../README.md).
