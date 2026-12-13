# Roadmap

## Parity matrix

| Area | Features | Milestone |
|---|---|---|
| Session | Login, reconnect, away and auto-away, privileges, change password, port mapping and port check | M1 |
| Search | Global, user, buddy and room search; wishlist; Nicotine+ filters (`filterin`, `filterout`, `filtersize`, `filterbr`, `filtercc`, `filtertype`, `filterlength`); excluded phrases; history | M1 / M3 |
| Downloads | Queue, folders, retry and resume, filters, destination templates, incomplete directory, after-finish actions, auto-clear, primary and alternative speed limits | M1 |
| Uploads | Slots, FIFO or round-robin, per-user limits, privileged and buddy priority, ban, geo-block, leecher groups, rate limit | M1 (fork patches 3–4) |
| Shares | Public, buddy and trusted shares; incremental scan with a watcher; attributes for every format | M1 (fork patch 5) |
| Social | Browse (save and load listings); user info with picture; buddies (notes, trusted, notify, prioritized); private messages; public and private rooms with operators, tickers, room wall, auto-join and logs; interests, recommendations and similar users | M1 / M3 / M7 |
| Desktop | Every Nicotine+ tab and dialog, tray, notifications, `slsk://` handler, translations, themes, keyboard shortcuts, chat commands | M3 |
| Plugins | Built-in replacements for the bundled Nicotine+ plugins; a sandboxed script runtime (Rhai; [scripts](../usage/scripts.md)) | M3 / M7 |
| slskd | `api/v0` in two phases; API keys with roles and CIDR; JWT; config and env compatibility; events, webhooks and scripts; Prometheus; Docker drop-in; relay controller and agent | M2 / M7 |
| Streaming | `/stream` gateway, aulos source, rmpd input and source, `/rest` facade | M5 |
| Automation | Wants, ranking, pipeline, verify, tag, import, library hooks | M6 |

## Milestones

| # | Scope | Done when (checked in CI) |
|---|---|---|
| D | UI design with the open-design skills: design system (`design/system/orf/`: DESIGN.md, tokens, gpui implementation notes), clickable mockups of every screen in dark and light, phone-width variants for the browser build, logo | Every screen and state is designed; a `design-review` pass has no open findings |
| M0 | Repo and workspace; CI (fmt, `clippy -D warnings`, deny, UI-free core guard, wasm32 clippy); the lib fork; client version reserved; e2e harness with soulfind and Nicotine+ `--headless` as a peer; CLI `login`, `search` and `get` | `orf get` downloads a file from a Nicotine+ peer on a local soulfind |
| M1 | Every P0 engine row of the matrix; store; share index; upload policy; NAT; importers; fork patches 1–8 upstreamed or pinned | Interop suite against Nicotine+ passes: search, transfers both ways with resume, browse, private messages, rooms, buddies, ban refusal, locked shares |
| M2 | `orfd`: native API, OpenAPI spec, WS events, auth, `/api/v0` phase 1 then 2, config compatibility, metrics, Docker, systemd; release pipeline from aulos (bare semver tags, Linux x86_64 and aarch64 tarballs with sha256) | Soularr's calls, made through slskd-api, all succeed against `orfd`; an slskd `/app` volume starts under the orf image |
| M3 | Desktop UI on `LocalBackend`, built in pure gpui from the D design system: every Nicotine+ tab and dialog, tray, notifications and `slsk://` | Screenshots of the running app match the D mockups screen by screen; parity checklist ticked |
| M4 | wasm32 UI on `RemoteBackend`, embedded in `orfd`; Pages build | trunk build in CI; browser screenshot against a live `orfd` |
| M5 | Fork patch 2; `StreamManager` and `/stream`; playcore `RangeReader`; aulos source; rmpd input and source; `/rest` facade | aulos and rmpd play a FLAC from a Nicotine+ peer on soulfind. Tests cover seeks inside, at and past the frontier, and a peer that drops mid-stream. |
| M6 | Automation pipeline; tagcore `naming`; verify; library hooks | A wanted MusicBrainz release ends up tagged in the library and in rmpd's database with no manual step |
| M7 | Interests UI, script runtime, relay, telemetry reports, firewalled children | Every row of the matrix ticked |

Order:

- D runs in parallel with M0 and M1.
- M0, then M1.
- After M1, M2 and M3 run in parallel; M3 also needs D.
- M4 needs M2.
- M5 and M6 need M1 and M2.

## Testing

- **Network**: soulfind at a pinned commit, two `orf` instances and one Nicotine+ headless peer, all on loopback. CI never touches the real Soulseek network.
- **slskd compatibility**: JSON fixtures recorded from a real slskd container for every `api/v0` route orf serves. Tests check that field names, types and enum values match.
- **Streaming**: a loopback peer serving FLAC, MP3, Opus and an M4A with its index (`moov`) at the end. The test server pattern from aulos's `HttpRangeReader` tests is reused against `/stream`.
- **Importers**: anonymised fixtures made from a real Nicotine+ config and queue files.

## Risks

| Risk | Mitigation |
|---|---|
| The fork drifts from an active upstream (v21, daily nightlies) | Small patches that only add hooks and no dependencies, sent upstream; weekly rebase; a CI job against upstream `develop` |
| One OS thread per actor at slskd scale | Stress benchmarks at slskd scale held: about 550 actor threads for 500 downloads, 24 upload slots and children, nothing lost (see [the fork](soulseek-rs-fork.md#scale)). If a larger load fails, propose an async transport upstream rather than work around it. |
| Time to first byte depends on the uploader's queue | Rank peers with free slots first, show the place in queue, prefetch the next track, and never restart at an offset without a free slot |
| gpui-ce wasm bundle size, and WebGPU/WebGL2 support on phones | Measured: the bundle is about 14 MB of WebAssembly, 5 MB with brotli (embedded in `orfd` pre-compressed). On phones without WebGPU or WebGL2 the page says so; Subsonic apps on `/rest` are the alternative |
| slskd's API changes | Compatibility is pinned to slskd `f373cd3`; fixtures are re-recorded on each slskd release |
| The server bans automation for flooding searches | Global search rate limit, the server's wishlist interval, and duplicate wants merged |

Back to the [documentation index](../README.md).
