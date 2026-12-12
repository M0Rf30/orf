# Automation

The pipeline takes something you want and turns it into tagged files in your library. Every step is saved before it runs, so a restart picks up where it left off. Every step also emits [events](daemon.md#events-webhooks-and-scripts). It runs in `orfd` and in the desktop app's local engine, and is configured in [`[automation]`](../configuration/settings-and-migration.md#automation); it is off until `enabled = true`.

1. **Wants** are one of:
   - a MusicBrainz **release** (an MBID or its musicbrainz.org URL);
   - a followed MusicBrainz **artist**: every `artist_check_hours`, each new release group of an `artist_release_types` type (no live albums or compilations) becomes a release want;
   - free text (a **query** want), searched as it is and imported with the tags the files carry. A wish of the wishlist can be turned into one.

   The Nicotine+-style wishlist is separate: each wish is sent as a wishlist search at the interval the server sets, and its results show up like any search. Lidarr keeps working through Soularr or Tubifarry on the [slskd-compatible API](daemon.md#slskd-compatibility).
2. **Search** with the `queries` templates (`%artist% %album%`, then `%album%`), with `excluded_phrases` sent as exclusions. A global limit (`search_interval_secs`) keeps automation from flooding the server.
3. **Rank** each folder found, criterion by criterion, so the choice is never a black box:
   - format by its place in `formats`, bitrate (or bit depth and sample rate for lossless);
   - track count against the release, and each track's duration within `duration_tolerance_secs`;
   - free slot and upload speed;
   - how often that user delivered before.

   A folder with the wrong track count, a track out of tolerance, an unlisted format or a low bitrate is rejected with the reason (`22 ≠ 9 tracks`).
4. **Download** the best folder into the staging folder. On failure, or no progress for `stall_minutes`, fall back to the next candidate, up to `max_candidates`.
5. **Verify**: track count and durations; a full decode (playcore) to catch truncated or corrupt files; with an `acoustid_key`, AcoustID fingerprints, of which most must match their track's recording. A folder that fails goes back to step 4.
6. **Tag**: match the files to the release's tracks and write its tags (tagcore), the front cover from the Cover Art Archive included.
7. **Import**: move and rename the files with the `naming` script (Picard's syntax: `%tag%` variables and `$functions`). When the destination exists, `on_conflict` renames, overwrites or skips.
8. **Notify the library**:
   - `update <dir>` on every `[[automation.mpd]]` server (rmpd or MPD);
   - `startScan` on every `[[automation.opensubsonic]]` server (Navidrome or any other);
   - webhooks and scripts (`AutomationJobCompleted`).

A want whose job failed is tried again after `retry_hours`. Jobs can be cancelled, retried, or told to skip the candidate they are downloading, from the Automation screen or the API (`/api/orf/v1/automation/…`, see the OpenAPI spec).

Not done yet: ListenBrainz and Last.fm loved tracks as wants, and the fake-lossless spectrum check.

Back to the [documentation index](../README.md).
