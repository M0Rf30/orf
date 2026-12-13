-- Wants may also follow a ListenBrainz or Last.fm user, whose loved tracks become query wants.
-- SQLite cannot change a CHECK in place, so the table is rebuilt (the migrations run with
-- foreign keys off, so the jobs that point at it are not cascaded away by the DROP).
CREATE TABLE wants_new (
    id           INTEGER PRIMARY KEY,
    kind         TEXT    NOT NULL CHECK (kind IN ('release', 'artist', 'query', 'listenbrainz', 'lastfm')),
    -- the release or artist MBID; the text of a query want; the user name of a feed
    target       TEXT    NOT NULL,
    title        TEXT    NOT NULL DEFAULT '',
    artist       TEXT    NOT NULL DEFAULT '',
    -- the release date as MusicBrainz gives it (YYYY, YYYY-MM or YYYY-MM-DD)
    date         TEXT    NOT NULL DEFAULT '',
    enabled      INTEGER NOT NULL DEFAULT 1,
    -- the artist or feed want that added this want
    parent_id    INTEGER REFERENCES wants (id) ON DELETE SET NULL,
    added_at     INTEGER NOT NULL,
    -- the last time a followed artist or feed was checked
    checked_at   INTEGER,
    -- set once a job brought the release into the library
    fulfilled_at INTEGER,
    UNIQUE (kind, target)
);
INSERT INTO wants_new (id, kind, target, title, artist, date, enabled, parent_id, added_at, checked_at, fulfilled_at)
    SELECT id, kind, target, title, artist, date, enabled, parent_id, added_at, checked_at, fulfilled_at FROM wants;
DROP TABLE wants;
ALTER TABLE wants_new RENAME TO wants;
