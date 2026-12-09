# Automation

This page describes planned behaviour; progress is tracked in the [roadmap](../development/roadmap.md).

The pipeline takes something you want and turns it into tagged files in your library. Every step is saved as it happens, so a restart picks up where it left off. Every step also emits [events](daemon.md#events-webhooks-and-scripts).

1. **Wants** come from:
   - the Nicotine+-style wishlist, searched at the interval the server sets;
   - MusicBrainz releases, and artists you follow;
   - later (P2), ListenBrainz and Last.fm loved tracks.

   Lidarr keeps working through Soularr or Tubifarry on the [slskd-compatible API](daemon.md#slskd-compatibility).
2. **Search**:
   - query templates (`artist album`, `album`, `artist track`) and excluded phrases;
   - a global search rate limit, so automation cannot flood the server.
3. **Rank** candidate folders by:
   - format and bitrate preference;
   - track count against the MusicBrainz release, and per-track duration within a tolerance;
   - free slot, queue length and upload speed;
   - how often that user delivered before.
4. **Download** the best folder. On failure or timeout, fall back to the next candidate.
5. **Verify** with:
   - track count and durations;
   - a full decode (playcore) to catch truncated or corrupt files;
   - AcoustID fingerprints (tagcore);
   - later (P1), a fake-lossless check on the spectrum.
6. **Tag**: match the files to the release and write the tags (tagcore), cover art included.
7. **Import**: move and rename the files with a naming template that uses Picard variable names. When the destination exists, rename, overwrite or skip.
8. **Notify the library**:
   - `update <dir>` on rmpd or MPD;
   - `startScan` on every configured OpenSubsonic server (Navidrome or any other);
   - webhooks, scripts and a desktop notification.

Back to the [documentation index](../README.md).
