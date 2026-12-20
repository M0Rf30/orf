# Automation

The pipeline takes something you want and turns it into tagged files in your library. Every step is saved before it runs, so a restart picks up where it left off. Every step also emits [events](daemon.md#events-webhooks-and-scripts). It runs in `orfd` and in the desktop app's local engine, and is configured in [`[automation]`](../configuration/settings-and-migration.md#automation); it is off until `enabled = true`.

1. **Wants** are one of:
   - a MusicBrainz **release** (an MBID or its musicbrainz.org URL);
   - a followed MusicBrainz **artist**: every `artist_check_hours`, each new release group of an `artist_release_types` type (no live albums or compilations) becomes a release want;
   - a followed **ListenBrainz** or **Last.fm** user: every `loved_check_hours`, the newest `loved_limit` tracks they love each become a query want ("Artist Title"), so only that track is fetched. A track that is already wanted is not added twice;
   - free text (a **query** want), searched as it is and imported with the tags the files carry. A wish of the wishlist can be turned into one.

   The Nicotine+-style wishlist is separate: each wish is sent as a wishlist search at the interval the server sets, and its results show up like any search. Lidarr keeps working through Soularr or Tubifarry on the [slskd-compatible API](daemon.md#slskd-compatibility).
2. **Search** with the `queries` templates (`%artist% %album%`, then `%album%`; `%year%` is the release's year), with `excluded_phrases` sent as exclusions. A global limit (`search_interval_secs`) keeps automation from flooding the server.
3. **Rank** each folder found, criterion by criterion, so the choice is never a black box:
   - format by its place in `formats`, bitrate (or bit depth and sample rate for lossless);
   - track count against the release, and each track's duration within `duration_tolerance_secs`;
   - free slot and upload speed;
   - how often that user delivered before.

   A folder with the wrong track count, a track out of tolerance, an unlisted format or a low bitrate is rejected with the reason (`22 ≠ 9 tracks`).
4. **Download** the best folder into the staging folder. A file that fails in a way that may pass (the connection to the server dropped, the peer went offline, orf restarted) is started again from its partial file after a short pause, up to four times, and the files already downloaded are kept. When the peer refuses a file (not shared, too many files or megabytes, banned), when a file still fails after its retries, or when nothing moves for `stall_minutes`, fall back to the next candidate, up to `max_candidates`.
5. **Verify**: track count and durations; a full decode (playcore) to catch truncated or corrupt files; with `verify_spectrum`, a look at the spectrum of lossless files (FLAC, WAV, AIFF, ALAC, APE, WavPack): lossy audio saved again as lossless stops at a sharp ceiling, between about 15 and 19.5 kHz, with nothing but noise above it, and a folder where most files do is rejected (`01 Song.flac is lossy audio in a lossless container: the spectrum stops at 16 kHz`). A real lossless file with a brickwall filter that low is rare, and `verify_spectrum = false` turns the check off. With an `acoustid_key`, AcoustID fingerprints, of which most must match their track's recording. A folder that fails goes back to step 4. With `replaygain` (on by default), the same decode measures each file's loudness (EBU R128, reference -18 LUFS, like beets' `targetlevel = 89`) and its true peak, and the tag step writes ReplayGain 2.0 track and album tags (the album being the folder's files, so gains stay right across discs); with `verify_decode = false` the files are decoded anyway. Tags a file already has are kept unless `replaygain_overwrite = true`. Files of a want without a release get the gain tags and nothing else. Opus files get the same `REPLAYGAIN_*` tags, not `R128_*` ones.
6. **Tag**: match the files to the release's tracks and write its tags (tagcore).
   - **Genres**: with `genres` (on), the release's MusicBrainz genres go to the `genre` tag: at most `max_genres` (3), each voted at least `genre_min_usage` percent (90) as often as the top one, joined into one value with `genre_separator` (`", "`; empty writes one value per genre).
   - **Free-text wants**: with `identify_queries` (on), the verified folder is looked up as a MusicBrainz release, by AcoustID fingerprints when `acoustid_key` is set and otherwise by a search on the files' artist and album tags (the folder's name when they have none). The candidate must have the files' track count, lengths within `duration_tolerance_secs` (a tenth of the tracks may be off) and matching titles; a confident match is tagged like a release want, cover and genres included. No match keeps the files' own tags. The MBID found is logged, not stored with the job.
   - **Cover**, in this order, each at least `cover_min_px` (500) on its shorter side: an image in the download folder (`cover`, `folder`, `front` or `album`, `.jpg`/`.jpeg`/`.png`, the largest), the Cover Art Archive (its original when the 500 px image is too small), then Discogs when `discogs_token` is set. The copy embedded in the files is scaled down to `cover_max_px` (1000) on its longer side; `cover.jpg` keeps the full size. `0` turns either limit off.
7. **Import**: move and rename the files with the `naming` script (Picard's syntax: `%tag%` variables and `$functions`). When the destination exists, `on_conflict` renames, overwrites or skips; two files of one release that get the same name are always numbered, never replaced. A move that fails (a library share that went away) is tried again after 3 and after 15 seconds; if it still fails the job fails but keeps the staged files, and the want's next job (after `retry_hours`, or a manual retry) imports them without downloading again. A `naming` script that does not parse is refused when the configuration loads.
8. **Notify the library**:
   - `update <dir>` on every `[[automation.mpd]]` server (rmpd or MPD);
   - `startScan` on every `[[automation.opensubsonic]]` server (Navidrome or any other);
   - webhooks and scripts (`AutomationJobCompleted`).

   A server that does not answer is tried twice more, after 2 and after 10 seconds; one that still fails is named on the job, which stays done, since the files are in the library.

A want whose job failed is tried again after `retry_hours`. Jobs can be cancelled, retried, or told to skip the candidate they are downloading, from the Automation screen or the API (`/api/orf/v1/automation/…`, see the OpenAPI spec).

## Naming presets

`naming` takes a script in Picard's syntax (without the extension). The Automation preferences list these ready-made ones; click one to fill the field, then edit it if you like. Line breaks in a script are ignored, as in Picard.

| Preset | Script | Example |
|---|---|---|
| Picard Preset 1 (Picard's default) | `$if2(%albumartist%,%artist%)/$if(%albumartist%,%album%/,)$if($gt(%totaldiscs%,1),$if($gt(%totaldiscs%,9),$num(%discnumber%,2),%discnumber%)-,)$if($and(%albumartist%,%tracknumber%),$num(%tracknumber%,2) ,)$if(%_multiartist%,%artist% - ,)%title%` | `Radiohead/OK Computer/07 Lucky`, `Artist/Box/03-07 Song` (ten discs or more), `Various Artists/Hits/04 Some Band - Song` |
| Picard Preset 2 | `%albumartist%/%album%/%tracknumber%. %title%` | `Radiohead/OK Computer/7. Lucky` |
| Picard Preset 3 | `$if2(%albumartist%,%artist%)/$if(%albumartist%,%album%/,)$if($gt(%totaldiscs%,1),%discnumber%-,)$if($and(%albumartist%,%tracknumber%),$num(%tracknumber%,2) ,)$if(%_multiartist%,%artist% - ,)%title%` | `Artist/Box/3-07 Song` |
| Artist/Album (Year)/[Disc-]NN Title (orf's default) | `$if2(%albumartist%,%artist%)/%album%$if(%date%, \($left(%date%,4)\))/$if($gt(%totaldiscs%,1),%discnumber%-,)$num(%tracknumber%,2) %title%` | `Radiohead/OK Computer (1997)/07 Lucky` |
| Artist/Year - Album/[Disc-]NN - Title | `$if2(%albumartist%,%artist%)/$if(%date%,$left(%date%,4) - ,)%album%/$if($gt(%totaldiscs%,1),%discnumber%-,)$num(%tracknumber%,2) - %title%` | `Radiohead/1997 - OK Computer/07 - Lucky` |
| beets default | `$if(%_multiartist%,Compilations,$if2(%albumartist%,%artist%))/%album%/$if($gt(%totaldiscs%,1),%discnumber%-,)$num(%tracknumber%,2) %title%` | `Compilations/Hits/04 Song` |
| Plex / Navidrome / Lidarr, with `Disc N` folders | `$if2(%albumartist%,%artist%)/%album%$if(%date%, \($left(%date%,4)\))/$if($gt(%totaldiscs%,1),Disc %discnumber%/,)$num(%tracknumber%,2) - $if(%_multiartist%,%artist% - ,)%title%` | `Artist/Box (2001)/Disc 3/07 - Song` |

`%_multiartist%` is set on every track of a release whose tracks have different artists.

## Job history

A job stays in the history after it ends. A finished job can be removed from the Automation screen, the API (`DELETE /automation/jobs/{id}`) or `orf want rm-job`; an active one cannot (cancel it first), and neither can the last try of a want that is enabled and not yet in the library, because removing it would start the want again at once: turn the want off or remove it instead. `[retention] jobs_days` removes finished jobs older than that many days on its own (`0` keeps them), always keeping the latest job of each want.

## Loved tracks

Follow a ListenBrainz or Last.fm user from the Wants tab or with `orf want add --listenbrainz USER` / `--lastfm USER`. The service is asked right away, so a user it does not know is refused.

- **ListenBrainz** needs nothing: loved tracks are public (`listenbrainz_url`).
- **Last.fm** answers only with an API key, free from last.fm/api: set `lastfm_api_key` (`lastfm_url`). The daemon's settings show it as `*****`.

Each check reads the newest `loved_limit` loved tracks and adds the ones that are not wants yet. A user whose service could not be reached is tried again after ten minutes. Turning a followed user off stops the checks; the wants it already added carry on.

## From the command line

`orf want` manages wants and jobs in the database without logging in; the desktop app or `orfd` that runs automation picks a change up at its next scheduler tick.

```sh
orf want add --release 6a09041b-0f79-3278-88d9-0552dd28d37f   # an MBID or a musicbrainz.org URL
orf want add --artist https://musicbrainz.org/artist/a74b1b7f-71a5-4011-9441-d0b5e4122711
orf want add --query "boards of canada geogaddi"
orf want add --listenbrainz some-user   # follow a user's loved tracks (also --lastfm)
orf want list [--json]            # id, kind, enabled, fulfilled, title, artist, stage of the latest job
orf want enable|disable <ID>
orf want rm <ID>
orf want jobs [--json]            # the 50 latest jobs: stage, error, library folder
orf want rm-job <ID>              # delete a finished job from the history
orf want search-release "ok computer" [--json]   # MusicBrainz hits to add with --release
orf want search-artist radiohead [--json]
```

A release or artist is looked up on MusicBrainz (at `[automation] musicbrainz_url`) for its title, artist and date, and a ListenBrainz or Last.fm user on that service; adding a want that exists prints it again. A release or loved track that a followed artist or user brought and that you removed is not added again by later checks; adding it yourself brings it back. A job that is running is not stopped by `disable` or `rm`; cancel it from the Automation screen or the API. Exit codes are the CLI's: 2 for an id that is not an MBID or URL, an empty query or an unknown want, 4 when MusicBrainz does not know the release or artist or a search finds nothing, 1 for any other failure (a user the loved-tracks service does not know, a service that does not answer).

Back to the [documentation index](../README.md).
