# Settings and migration

This page describes the settings and the `orf import` commands; progress is tracked in the [roadmap](../development/roadmap.md).

## Settings

| What | Where |
|---|---|
| Settings | `orf.toml` in the XDG config directory, overridable with `ORF_*` environment variables |
| State | An SQLite database in the XDG data directory (transfers, searches, messages, events, users, shares, automation jobs) |
| Secrets, desktop | The system keyring (Secret Service, falling back to kernel keyutils), with the same stores as aulos |
| Secrets, daemon | Environment variables or a file, since a headless service has no keyring |

`orf.toml` has a few top-level keys and a table for each area. Each top-level key has an `ORF_*` variable that overrides it, and `ORF_CONFIG` or `--config` (before the command) names another file. An unknown key is an error, so a typo does not pass silently.

| Key | Variable | Default |
|---|---|---|
| `server` | `ORF_SERVER` | `server.slsknet.org:2416` |
| `username` | `ORF_USERNAME` | none |
| `password` | `ORF_PASSWORD` | none |
| `password_file` | `ORF_PASSWORD_FILE` | none |
| `listen_port` | `ORF_LISTEN_PORT` | `2234` (`0` takes any free port) |
| `download_dir` | `ORF_DOWNLOAD_DIR` | `orf` in the XDG downloads directory |
| `database` | `ORF_DATABASE` | `orf/orf.db` in the XDG data directory |

A password set in the environment replaces the file's `password` and `password_file`. There is no keyring yet.

Speeds are in KiB/s, sizes in MiB, and `0` means no limit unless a key says otherwise.

### `[profile]`

What other users see in your user info.

| Key | Default |
|---|---|
| `description` | empty |
| `picture` | none (a path to an image) |

### `[downloads]`

| Key | Default |
|---|---|
| `incomplete_dir` | none (files are kept in `download_dir` until complete; with a folder, each download keeps its partial file there, in a folder of its own that a restarted download finds again, and the finished file is moved to the download directory) |
| `speed_limit` | `0` |
| `speed_limit_alt` | `0` (the limit to switch to for a while; the protocol library switches the download and upload limits together) |
| `filters` | none (regular expressions; a file whose name, the last part of its path, matches one is refused when it is queued, and `orf get` exits with 6) |

`ORF_DOWNLOAD_SPEED_LIMIT` overrides `speed_limit`.

### `[search]`

| Key | Default |
|---|---|
| `response_limit` | `100` (a search of yours ends after this many responses) |
| `file_limit` | `10000` (or after this many files) |
| `incoming_max_results` | `150` (files sent back for one search by someone else) |
| `incoming_concurrency` | `10` (searches by others answered at once) |
| `incoming_per_second` | `0` (searches by others answered per second; `0` is no limit) |
| `incoming_circuit_breaker` | `500` (searches by others waiting for a turn before new ones are dropped; `0` is no limit) |
| `incoming_filters` | none (regular expressions; a search by someone else whose text matches one is not answered) |

### `[retention]`

How long history is kept, in days; `0` keeps it for ever. Keys: `searches_days`, `transfers_days` (finished ones), `messages_days`, `events_days`, `jobs_days` (finished [automation](../usage/automation.md#job-history) jobs; the latest job of each want is kept).

### `[rooms]`

`auto_join` is a list of room names to join after logging in.

### `[shares]`

Folders other users can browse and download from. The index is built in memory from the database, and `orf` rescans a folder, reading only files whose size or modification time changed, when it starts and while it runs.

| Key | Default |
|---|---|
| `roots` | none; each is a `[[shares.roots]]` table with `path`, an optional `name` (what peers see, the folder's own name otherwise) and `level` (`public`, `buddy` or `trusted`, default `public`) |
| `filters` | `\.ini$`, `thumbs.db`, `.ds_store` (regular expressions; a path that matches is not shared) |
| `hidden` | `false` (share names that start with a dot) |
| `reveal_buddy` | `false` (show buddy-only files, locked, to everyone) |
| `reveal_trusted` | `false` (show trusted-only files, locked, to everyone below trusted) |
| `scan_on_startup` | `true` |
| `watch` | `true` (rescan a folder when its files change) |
| `watch_debounce_secs` | `3` |
| `follow_symlinks` | `true` (share a symlinked file even when it points outside every share root; with `false` only links that point inside a root are shared. Symlinked folders are never followed) |

A buddy sees public and buddy files, a trusted buddy sees all three, and your own username always counts as public. `ORF_SHARED_DIRS` (a `:`-separated list) replaces `roots` with public folders, for containers.

### `[uploads]`

| Key | Default |
|---|---|
| `slots` | `2` (uploads at once; `0` is no cap) |
| `speed_limit` | `0` (total, KiB/s) |
| `speed_limit_alt` | `0` |
| `strategy` | `round_robin` (the user who waited longest goes first) or `fifo` |
| `queue_files` | `0` (files one user may have queued) |
| `queue_megabytes` | `0` |
| `buddies_no_limits` | `false` |
| `prioritize_buddies` | `false` (serve every buddy first; buddies marked "prioritized" always are) |
| `ban_message` | empty (what a banned user is told) |

`ORF_UPLOAD_SLOTS` and `ORF_UPLOAD_SPEED_LIMIT` override `slots` and `speed_limit`.

Priorities are numbers, lower first: prioritized buddies `100`, everybody else `500`, leechers `999`; among users of the same priority the server's privileged users go first. Bans (users and addresses, as exact addresses, `10.*.*.*` patterns or CIDR blocks) and ignores live in the database, not in the file.

`[uploads.geoblock]` refuses people from some countries (not buddies): `enabled`, `database` (a DB-IP Lite country `.mmdb` file, required when enabled), `countries` (two-letter codes) and `message`.

`[uploads.leechers]` ranks users who share little last: `enabled` (default `false`), `min_files` and `min_directories` (default `1` each; fewer is a leecher), and the group keys below, defaulting to priority `999`, one slot and 100 KiB/s. Buddies are never leechers.

`[uploads.groups.NAME]` is a group of users with their own rules: `members` (usernames) and, each optional and falling back to the `[uploads]` value, `priority`, `queue_files` and `queue_megabytes`. A group's `strategy`, `slots` and `speed_limit` apply to its members' uploads only: the group's slots are the most of them running at once, its speed limit is shared by all of them, and its strategy orders them among themselves. They also count against the `[uploads]` slots and speed limit, so the tighter of the two holds. The leecher group has the same keys.

### `[network]`

| Key | Default |
|---|---|
| `upnp` | `true` (open the listen port on the router with UPnP) |
| `nat_pmp` | `true` (the fallback when UPnP finds no router) |
| `port_check` | `false` (ask an outside web service whether the port is open) |
| `port_check_url` | `http://www.slsknet.org/porttest.php?port={port}` (plain HTTP only; the answer must say `<port>/tcp open` or `closed`) |
| `accept_children` | `true` (take distributed children, firewalled ones included, and relay searches to them; at most 10, fewer on a slow connection, and only while orf has a parent itself) |

`ORF_UPNP`, `ORF_PORT_CHECK` and `ORF_ACCEPT_CHILDREN` override `upnp`, `port_check` and `accept_children`. The port check is off by default because the service sees your address.

### `[streaming]`

| Key | Default |
|---|---|
| `cache_dir` | `orf/stream-cache` in the XDG cache directory |
| `cache_mib` | `4096` (the cache evicts least recently used finished streams above this) |
| `restart_gap_mib` | `8` (a read this far past the frontier restarts the transfer at the offset, when the peer advertised a free slot) |

See [streaming](../usage/streaming.md).

### `[automation]`

| Key | Default |
|---|---|
| `enabled` | `false` (wants are kept but nothing is searched or downloaded for them; the wishlist is searched either way) |
| `library_dir` | `<download_dir>/library` |
| `staging_dir` | `<download_dir>/.automation` (candidate folders are downloaded here before they are verified) |
| `naming` | `$if2(%albumartist%,%artist%)/%album%$if(%date%, \($left(%date%,4)\))/$if($gt(%totaldiscs%,1),%discnumber%-,)$num(%tracknumber%,2) %title%` (Picard's naming script, without the extension; the Automation preferences offer Picard's presets and others, listed in [Automation](../usage/automation.md#naming-presets)) |
| `on_conflict` | `rename` (or `overwrite`, `skip`) |
| `queries` | `["%artist% %album%", "%album%"]` (tried in order; a query want searches its own text) |
| `excluded_phrases` | `[]` (sent as `-word` with every automation search) |
| `search_interval_secs` | `60` (at least 10 between two automation searches) |
| `search_timeout_secs` | `15` |
| `formats` | `["flac", "mp3", "opus", "ogg", "m4a"]` (best first; folders in other formats are rejected) |
| `min_bitrate` | `192` (kbit/s, lossy files) |
| `duration_tolerance_secs` | `3` |
| `max_candidates` | `5` |
| `stall_minutes` | `30` (a download without progress this long falls back to the next candidate) |
| `retry_hours` | `24` (a failed want is tried again after this; `0` never) |
| `verify_decode` | `true` |
| `replaygain` | `true` (measures each file's loudness during the decode and writes `REPLAYGAIN_TRACK_GAIN`, `_TRACK_PEAK`, `_ALBUM_GAIN` and `_ALBUM_PEAK` against -18 LUFS; the album is the job's files) |
| `replaygain_overwrite` | `false` (keeps ReplayGain tags a file already has; `true` replaces them) |
| `verify_spectrum` | `true` (rejects a folder of lossless files whose spectrum has the sharp ceiling of lossy audio; it decodes the files even with `verify_decode = false`) |
| `acoustid_key` | empty (no fingerprint check) |
| `cover_art` | `true` (embedded, and `cover.jpg` in the album folder) |
| `cover_min_px` | `500` (a cover whose shorter side is smaller is skipped for the next source; `0` takes any) |
| `cover_max_px` | `1000` (the embedded copy is scaled down to this on its longer side; `cover.jpg` stays full size; `0` never scales) |
| `discogs_token` | empty (a Discogs personal access token; with one, Discogs is the last cover source; hidden in the settings API) |
| `genres` | `true` (writes the release's MusicBrainz genres to `genre`) |
| `max_genres` | `3` |
| `genre_separator` | `", "` (joins the genres into one value; empty writes one value per genre) |
| `genre_min_usage` | `90` (keeps genres voted at least this percent as often as the top one) |
| `identify_queries` | `true` (finds the MusicBrainz release of a folder downloaded for a free-text want, by AcoustID or a search on its tags, and tags it from that release) |
| `musicbrainz_url` | `https://musicbrainz.org` |
| `artist_check_hours` | `24` |
| `artist_release_types` | `["album", "ep"]` |
| `loved_check_hours` | `24` (how often a followed ListenBrainz or Last.fm user is checked; `0` once) |
| `loved_limit` | `100` (newest loved tracks read per check) |
| `listenbrainz_url` | `https://api.listenbrainz.org` |
| `lastfm_url` | `https://ws.audioscrobbler.com/2.0/` |
| `lastfm_api_key` | empty (needed to follow a Last.fm user) |
| `[[automation.mpd]]` | `address` (`host:port` or a socket path), `password`, `music_dir` (the server's music directory as seen locally; the library when absent) |
| `[[automation.opensubsonic]]` | `url`, `username`, `password` |

The daemon's `GET /settings` shows the AcoustID key, the Last.fm key and the passwords as `*****`; sending `*****` back keeps them. See [automation](../usage/automation.md).

### `[scripts]`

| Key | Default |
|---|---|
| `enabled` | `[]` (the file names, such as `auto-reply.rhai`, of the scripts that run; a script that is not listed never runs) |
| `dir` | `scripts` next to `orf.toml` |
| `timeout_ms` | `1000` (10 to 60000; what one call of a script may take, and the time it has to load) |
| `memory_limit_mb` | `32` (1 to 1024; per script) |
| `actions_per_minute` | `60` (what one script may ask of orf: messages, searches, downloads; `0` allows none) |

Switching a script on or off in the app or with `PATCH /api/orf/v1/scripts/{name}` updates `enabled` and applies at once; the limits apply at the next start. See [scripts](../usage/scripts.md).

### `[helpers]`

The built-in helpers replace the Nicotine+ plugins of the same name. Each is off until its `enabled` is `true`, and applies at once when changed in the app.

| Key | Default |
|---|---|
| `anti_shout.enabled` | `false` (a chat line in capitals is shown capitalised like sentences, with ` [as]` after it; text with `://` in it is left alone) |
| `anti_shout.max_caps_percent` | `60` (0 to 100; capitals per hundred lowercase letters above which a line is shouting; a line of capitals only always is) |
| `anti_shout.min_length` | `10` (lines this long or shorter are left alone) |
| `spam_filter.enabled` | `false` (drops the lines below from what arrives) |
| `spam_filter.min_length` | `200` (a room line this long with fewer than `max_diff_characters` different characters is ASCII art and is dropped) |
| `spam_filter.max_diff_characters` | `10` |
| `spam_filter.max_length` | `400` (a longer room line is dropped) |
| `spam_filter.phrases` | `[]` (a room line or private message containing one, in any case, is dropped; none may be blank) |
| `multipaste.enabled` | `false` (a message of several lines is sent as one message per non-empty line) |
| `multipaste.max_public_lines` | `4` (at least 1; the most lines sent to a room, the rest are dropped) |
| `multipaste.max_private_lines` | `8` (at least 1; the same for a user) |
| `leech_detector.enabled` | `false` (a user who downloads from us but shares fewer files or folders than the minimums gets the message once their upload is done, once ever; buddies are never messaged) |
| `leech_detector.min_files` | `1` |
| `leech_detector.min_folders` | `1` (at least 1) |
| `leech_detector.message` | `Please consider sharing more files if you would like to download from me again. Thanks :)` (each line is a message of its own; `%files%` and `%folders%` stand for the minimums; empty only logs the leecher) |
| `auto_browse.enabled` | `false` (the shares of the listed users are browsed when they come online) |
| `auto_browse.users` | `[]` |
| `now_playing_sender.enabled` | `false` (each new track of `[now_playing]` is said in the listed rooms) |
| `now_playing_sender.rooms` | `[]` |

Dropped chat lines are logged. The filters run in the engine, so the daemon and the desktop app show the same text.

### `[now_playing]`

What `/now` says and the now-playing sender sends.

| Key | Default |
|---|---|
| `source` | `mpris` (`mpris`: a media player on the session bus; `listenbrainz`: the `playing-now` of `username`; `lastfm`: the latest scrobble of `username`, needs `lastfm_api_key`; `librefm`: the latest scrobble of `username`; `command`: the first line `command` prints) |
| `player` | empty (the MPRIS player, such as `aulos`; empty takes the first one) |
| `username` | empty (the ListenBrainz, Last.fm or Libre.fm user) |
| `lastfm_api_key` | none |
| `command` | empty (run by `sh -c`) |
| `format` | `$n` (not blank) |

The format takes Nicotine+'s placeholders: `$n` artist - title, `$t` title, `$a` artist, `$b` album, `$c` comment, `$k` track number, `$l` length, `$y` year, `$r` bitrate, `$f` file, `$p` player.

### `[daemon]`

The daemon's own settings, in slskd's layout: `web`, `integration`, `metrics` and `relay`. `integration.webhooks` and `integration.scripts` are slskd's webhooks and scripts for events such as a finished download; both `orfd` and the desktop app deliver them. orf keeps the table as it is when the app writes `orf.toml` back.

## Importing from Nicotine+

```
orf import nicotine [--config FILE] [--data DIR] [--dry-run]
```

`--config` is Nicotine+'s settings file (default `~/.config/nicotine/config`) and `--data` the directory with `downloads.json` and `uploads.json` (default `~/.local/share/nicotine`). To write somewhere other than the default `orf.toml`, give orf's own `--config` (or `ORF_CONFIG`) before the command: `orf --config ./orf.toml import nicotine`.

The command changes `orf.toml` only where Nicotine+ has a setting, so an existing file keeps its other keys (its comments are lost; the old file is kept as `orf.toml.bak`), and the file is written readable by its owner only. The rows go into the database. Running it again adds nothing new, and a buddy orf already has keeps the flags it has. `--dry-run` prints the `orf.toml` it would write and changes nothing. Whatever cannot be carried over is listed on standard error as `note:` lines.

| Nicotine+ | orf |
|---|---|
| `[server]` `server`, `login`, `passw` | `server`, `username`, `password` (as plain text, the way Nicotine+ keeps it) |
| `portrange` (first port), `upnp` | `listen_port`, `[network] upnp` |
| `autojoin` | `[rooms] auto_join` |
| `userlist` (note, notify, prioritized, trusted, last seen, country) | the buddies |
| `banlist`, `ignorelist`, `ipblocklist`, `ipignorelist` | the ban and ignore lists |
| `autosearch` | the wishlist |
| `[transfers]` `downloaddir`, `incompletedir` | `download_dir`, `[downloads] incomplete_dir` |
| `shared`, `buddyshared`, `trustedshared` | `[[shares.roots]]` with level `public`, `buddy` and `trusted` |
| `reveal_buddy_shares`, `reveal_trusted_shares`, `rescanonstartup` | `[shares] reveal_buddy`, `reveal_trusted`, `scan_on_startup` |
| `uploadlimit`, `uploadlimitalt`, `use_upload_speed_limit` | `[uploads] speed_limit` (the limit Nicotine+ has switched on, none when it is off), `speed_limit_alt` |
| `downloadlimit`, `downloadlimitalt`, `use_download_speed_limit` | the same under `[downloads]` |
| `useupslots`, `uploadslots` | `[uploads] slots` (only when Nicotine+ limits by slots) |
| `fifoqueue`, `preferfriends`, `friendsnolimits` | `[uploads] strategy`, `prioritize_buddies`, `buddies_no_limits` |
| `filelimit`, `queuelimit` | `[uploads] queue_files`, `queue_megabytes` |
| `usecustomban`, `customban` | `[uploads] ban_message` |
| `geoblockcc`, `customgeoblock` | `[uploads.geoblock] countries`, `message` (see below) |
| `enablefilters`, `downloadfilters` | `[downloads] filters`, as case-insensitive expressions for the whole file name (only when the filters are on) |
| `[userinfo]` `descr`, `pic` | `[profile] description`, `picture` |
| `[searches]` `maxresults` | `[search] incoming_max_results` |
| `downloads.json`, `uploads.json` | the transfer history: finished transfers stay finished, "Paused" and "Aborted" stay paused (queued, to be resumed), "Filtered" is rejected, the rest becomes failed |

Not imported: the search history, bandwidth-based upload limits (`useupslots = False`; orf keeps its own slot count), and the settings of the interface. The geo-block countries are imported, but the geo-block stays off: it needs a country database (`[uploads.geoblock] database`) before it can be turned on.

## Importing from slskd

`orfd` reads `slskd.yml` and the `SLSKD_*` environment variables directly, so an slskd container keeps its configuration when you switch the image. `orf import slskd` converts them to `orf.toml` once, and also imports the transfer history when slskd's database is readable.

```
orf import slskd [slskd.yml] [--database FILE] [--dry-run]
```

The `SLSKD_*` variables of the environment are applied over the file, as slskd does, so the file may be left out when the variables say everything. List variables are separated by semicolons. `--database` is slskd's `transfers.db`; by default it is `data/transfers.db` in `$SLSKD_APP_DIR` or in slskd's data directory, and a missing default is skipped with a note. The orf side works as for Nicotine+: only the keys slskd sets change, rows are added once, and `--dry-run` shows the result.

| slskd (`slskd.yml` key, variable) | orf |
|---|---|
| `soulseek.address`, `port`; `SLSKD_SLSK_ADDRESS`, `SLSKD_SLSK_PORT` | `server` (`address:port`, only when an address is set) |
| `soulseek.username`, `password`; `SLSKD_SLSK_USERNAME`, `SLSKD_SLSK_PASSWORD` | `username`, `password` (as plain text) |
| `soulseek.listen_port`; `SLSKD_SLSK_LISTEN_PORT` | `listen_port` |
| `soulseek.description`, `picture`; `SLSKD_SLSK_DESCRIPTION`, `SLSKD_SLSK_PICTURE` | `[profile] description`, `picture` |
| `directories.downloads`, `incomplete`; `SLSKD_DOWNLOADS_DIR`, `SLSKD_INCOMPLETE_DIR` | `download_dir`, `[downloads] incomplete_dir` |
| `shares.directories`; `SLSKD_SHARED_DIR` | `[[shares.roots]]` (public; `[Alias]/path` names the folder; `!/path` exclusions are noted, not imported) |
| `shares.filters`; `SLSKD_SHARE_FILTER` | `[shares] filters` |
| `transfers.upload.slots`, `speed_limit`; `SLSKD_UPLOAD_SLOTS`, `SLSKD_UPLOAD_SPEED_LIMIT` | `[uploads] slots`, `speed_limit` |
| `transfers.download.speed_limit`; `SLSKD_DOWNLOAD_SPEED_LIMIT` | `[downloads] speed_limit` |
| `transfers.upload.limits.queued` and the same in `groups.default` | `[uploads] queue_files`, `queue_megabytes` (the tighter of the two) |
| `groups.default.upload.strategy` | `[uploads] strategy` (`roundrobin`, `firstinfirstout`) |
| `groups.leechers` | `[uploads.leechers]`, switched on |
| `groups.user_defined.NAME` | `[uploads.groups.NAME]` |
| `groups.blacklisted` `members`, `cidrs` | the ban lists (`patterns` and `blacklist.file` are noted, not imported) |
| `rooms`; `SLSKD_ROOMS` | `[rooms] auto_join` |
| `filters.search.request`; `SLSKD_SEARCH_REQUEST_FILTER` | `[search] incoming_filters` |
| `throttling.search.incoming` `concurrency`, `circuit_breaker`, `response_file_limit` | `[search] incoming_concurrency`, `incoming_circuit_breaker`, `incoming_max_results` |
| `retention.search`, `transfers`, `logs` (minutes, minutes, days) | `[retention] searches_days`, `transfers_days` (the longest of them), `events_days` |
| `transfers.db` | the transfer history, without the rows slskd marked removed |

Not imported: the web, authentication and integration settings, which have no counterpart in the engine's configuration (`orfd` reads them itself, see [the daemon](../usage/daemon.md)), and the `relay` section, which only `orfd` uses and reads from `slskd.yml`, the `[daemon]` table and `SLSKD_RELAY_*` (see [the relay](../usage/daemon.md#relay)), and the daily and weekly upload limits.

Back to the [documentation index](../README.md).
