# soulseek-rs fork

`soulseek-rs-lib` (v22.0.0, MIT, no dependencies besides `libc` on unix) implements every Soulseek message still in use, as listed in its `docs/protocol-coverage.md`. Three things stand in orf's way:

- The lib is a set of blocking `std::net` actors.
- Results used to come out only through polling: `take_private_messages`, `take_room_events`, `take_upload_events`, `take_browse_result` and `get_search_results`.
- Downloads always go to `{final}.{md5[..8]}.part`, and the resume offset is always the length of that `.part` file.

The fork lives at `M0Rf30/soulseek-rs-upstream`, branch `orf`, rebased onto upstream `develop`. Each patch below is a separate upstream PR and adds no dependencies. Patch 8 is upstream (michel/soulseek-rs#222), so the branch no longer carries it.

| # | Patch | Needed for |
|---|---|---|
| 1 | **Push events**: `Client::subscribe() -> Receiver<ClientEvent>`. Covers private messages; room events and tickers; user status and stats; search responses as they arrive; transfer state and uploads; browse, folder and user-info replies; and session loss. The `take_*` functions stay. | Everything: removes polling |
| 2 | **Download sink and offset**: `DownloadTarget::{Dir(PathBuf), Sink(Box<dyn DownloadSink>)}`, where `DownloadSink` has `write_at(offset, &[u8])`, `finish` and `abort`. The caller chooses `start_offset`. Retry policy is `Resume \| Overwrite` (slskd's `RetryPartialStrategy`). | [Streaming](../usage/streaming.md), resume policy |
| 3 | **Upload rate limit**: the existing `utils/rate_limit.rs` token bucket applied to uploads too, with primary and alternative limits switchable at runtime, for downloads as well as uploads | Nicotine+ parity |
| 4 | **Upload policy hook**: `UploadPolicy::decide(user, ip, file) -> Accept{priority, group} \| Refuse(reason)`; a group is a named set of slots, a speed limit and a queue order. Refusals use the protocol's strings (`Banned`, `Too many files`, `Too many megabytes`, `File not shared.`). Covers per-user file and byte limits, buddy and privileged priority, FIFO or round-robin, and leecher groups. | Bans, geo-block, queue limits |
| 5 | **Share index trait**: `ShareIndex` with `search`, `browse_listing`, `folder_contents` and `resolve(virtual_path)`, plus public, buddy and trusted permission levels (locked results). Replaces the in-memory full rescan. | Large shares, buddy-only shares |
| 6 | **Own profile**: description, picture, slots and queue size in `UserInfoResponse` | User info |
| 7 | **Per-search limits and incoming-search throttle** (slskd's `FileLimit`, `ResponseLimit` and `throttling.search.incoming`), and a cap on the searches waiting to be answered (`incoming_backlog`) | slskd compatibility |
| 8 | Fix: `From<String>` maps to `SoulseekRs::CompressionError` | Error handling |
| 9 | **Firewalled children**: a child that cannot reach our listener asks the server to broker a `D` link; the fork dials it, answers with `PierceFirewall` and carries it as a child, and answers `CantConnectToPeer` only when it has no room or cannot reach it | Distributed network health |

Not planned: obfuscated connections. Nicotine+ doesn't implement them either.

## How orf uses it

The fork's patches 1–7 and 9 are in use, pinned in `Cargo.lock` at the head of the `orf` branch.

- `orf-core` reads `Client::subscribe()` on one thread per session and turns what it gets into its own events and into answers for the searches, downloads and browses waiting for them. Nothing polls the library.
- The word index (`shares`) implements the fork's `ShareIndex`, and the upload policy implements `UploadPolicy`; orf has no copies of those traits. The policy never panics: a panic refuses the request.
- The fork owns the upload queue: slots, FIFO or round-robin order, and the ranking of privileged users within a priority. orf keeps a ledger of what each user has queued, to apply the queue limits, and reconciles it with the fork's queue.
- The primary and alternative upload limits, the download limit, the profile and the search limits are set on the client at login.
- Group rules go to the library as named groups (`Client::set_upload_group`; the policy names the group in `UploadDecision::Accept`): slots, a speed limiter that draws from the total one, and a queue order. `incoming_circuit_breaker` is `SearchLimits::incoming_backlog`, the searches waiting for the library's operations thread.

## Scale

The fork's `examples/stress.rs` ran at slskd scale on loopback against soulfind, on a 20-core Linux machine, release build: 1024 mock seeders, 128 searches, 500 downloads at once, 256 mock leechers queueing uploads behind 24 upload slots, 128 browses, 25 mock children dialling in with 200 searches fed down to them, and 1 MiB or 4 MiB files.

| | 1 MiB files | 4 MiB files |
|---|---|---|
| Downloads completed | 500/500 | 500/500 |
| Uploads completed (24 slots) | 256/256 | 256/256 |
| Browses answered | 128/128 | 128/128 |
| Children taken | 10/25 | not run |
| Searches reaching a taken child | 200/200 each | not run |
| Run time | 33 s | 43 s |
| Peak actor threads (`soulseek-*`) | 553 | 568 |
| Peak threads, client and 1300 mock threads | 3745 | 3516 |
| Peak resident memory, client and mocks | 165 MiB | 261 MiB |
| Aggregate rate | 23 MiB/s | 71 MiB/s |

One OS thread per actor holds at this scale: the client's own threads are about one per concurrent peer (a little over 500 for 500 downloads, uploads and children together), memory is small, and no transfer, upload, browse or child search was lost. The same run on the `orf` branch before the group and backlog patches gave the same counts, so they cost nothing measurable. Things the numbers do not show:

- The rate is limited by the mock peers sharing one process and the disk, not by the client; one 4 MiB run on a busy disk went far slower (13 MiB/s) before it was repeated at 71 MiB/s.
- The search score is 100/128 because the client keeps the results of the last 100 searches (`MAX_SEARCHES`) and drops older ones; no search was lost to load.
- A client carries at most 10 children (`MAX_CHILDREN`, the Nicotine+ cap), where slskd's default limit is 25. The extra children are turned away and none of the carried ones lost a search. Raising the cap is a setting away if it ever matters.
- It was not run on a small machine or with a low `ulimit -n`; the harness raises the descriptor limit to 20000, and a client with 500 peers needs a few thousand descriptors.

So no async transport is proposed. The harness changes (`STRESS_CHILDREN`, the client's own thread count and peak memory) are in the fork's `benchmarks/README.md`.

The e2e suites run against soulfind at the commit soulseek-rs CI pins (`27b577dc`), with Nicotine+ 3.3.11 as the peer.

Back to the [documentation index](../README.md).
