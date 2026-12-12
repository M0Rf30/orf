-- What automation is asked to get: a MusicBrainz release, a followed MusicBrainz artist (whose
-- new releases become release wants) or free text.
CREATE TABLE wants (
    id           INTEGER PRIMARY KEY,
    kind         TEXT    NOT NULL CHECK (kind IN ('release', 'artist', 'query')),
    -- the release or artist MBID; the text of a query want
    target       TEXT    NOT NULL,
    title        TEXT    NOT NULL DEFAULT '',
    artist       TEXT    NOT NULL DEFAULT '',
    -- the release date as MusicBrainz gives it (YYYY, YYYY-MM or YYYY-MM-DD)
    date         TEXT    NOT NULL DEFAULT '',
    enabled      INTEGER NOT NULL DEFAULT 1,
    -- the artist want that added this release want
    parent_id    INTEGER REFERENCES wants (id) ON DELETE SET NULL,
    added_at     INTEGER NOT NULL,
    -- the last time a followed artist was checked for new releases
    checked_at   INTEGER,
    -- set once a job brought the release into the library
    fulfilled_at INTEGER,
    UNIQUE (kind, target)
);

-- One run of the pipeline for a want.
CREATE TABLE automation_jobs (
    id           INTEGER PRIMARY KEY,
    want_id      INTEGER NOT NULL REFERENCES wants (id) ON DELETE CASCADE,
    -- queued, searching, ranking, downloading, verifying, tagging, importing, notifying,
    -- done, failed, cancelled
    stage        TEXT    NOT NULL,
    -- the rank of the candidate being tried
    candidate    INTEGER,
    -- JSON array of the transfer ids of that candidate's download
    transfer_ids TEXT    NOT NULL DEFAULT '[]',
    -- the folder the candidate is downloaded to
    staging_dir  TEXT,
    -- the folder the release was imported to
    library_dir  TEXT,
    error        TEXT,
    created_at   INTEGER NOT NULL,
    updated_at   INTEGER NOT NULL,
    finished_at  INTEGER
);
CREATE INDEX automation_jobs_by_want ON automation_jobs (want_id);
CREATE INDEX automation_jobs_by_stage ON automation_jobs (stage);

-- The folders a job's searches found, ranked.
CREATE TABLE automation_candidates (
    job_id    INTEGER NOT NULL REFERENCES automation_jobs (id) ON DELETE CASCADE,
    rank      INTEGER NOT NULL, -- 1 is the best
    username  TEXT    NOT NULL,
    directory TEXT    NOT NULL, -- the remote folder, backslash separated
    -- JSON array of the folder's audio files: {path, size, bitrate, duration, sample_rate, bit_depth}
    files     TEXT    NOT NULL,
    score     INTEGER NOT NULL, -- points
    -- JSON array of {criterion, points, detail}
    reasons   TEXT    NOT NULL DEFAULT '[]',
    -- why the candidate cannot be used, when it cannot
    rejected  TEXT,
    -- pending, downloading, failed, chosen
    state     TEXT    NOT NULL DEFAULT 'pending',
    -- why a tried candidate failed
    failure   TEXT,
    PRIMARY KEY (job_id, rank)
);
