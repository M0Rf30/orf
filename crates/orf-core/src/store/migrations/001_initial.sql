-- Transfers, both directions. `state` holds slskd's TransferStates flags.
CREATE TABLE transfers (
    id               INTEGER PRIMARY KEY,
    direction        INTEGER NOT NULL CHECK (direction IN (0, 1)), -- 0 download, 1 upload
    username         TEXT    NOT NULL,
    remote_path      TEXT    NOT NULL,
    local_path       TEXT,
    size             INTEGER NOT NULL DEFAULT 0,
    start_offset     INTEGER NOT NULL DEFAULT 0,
    bytes_transferred INTEGER NOT NULL DEFAULT 0,
    state            INTEGER NOT NULL,
    queue_position   INTEGER,
    average_speed    INTEGER NOT NULL DEFAULT 0,
    exception        TEXT,
    batch_id         TEXT,
    bitrate          INTEGER,
    duration         INTEGER,
    sample_rate      INTEGER,
    bit_depth        INTEGER,
    vbr              INTEGER NOT NULL DEFAULT 0,
    requested_at     INTEGER NOT NULL,
    enqueued_at      INTEGER,
    started_at       INTEGER,
    ended_at         INTEGER
);
CREATE INDEX transfers_by_direction ON transfers (direction, state);
CREATE INDEX transfers_by_user ON transfers (username);
CREATE INDEX transfers_by_end ON transfers (ended_at);

-- Searches and what came back, kept for a retention window.
CREATE TABLE searches (
    id                 INTEGER PRIMARY KEY,
    token              INTEGER NOT NULL,
    query              TEXT    NOT NULL,
    scope              TEXT    NOT NULL, -- global, buddies, wishlist, room:<name>, user:<name>
    started_at         INTEGER NOT NULL,
    ended_at           INTEGER,
    response_count     INTEGER NOT NULL DEFAULT 0,
    file_count         INTEGER NOT NULL DEFAULT 0,
    locked_file_count  INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX searches_by_start ON searches (started_at);

CREATE TABLE search_responses (
    id           INTEGER PRIMARY KEY,
    search_id    INTEGER NOT NULL REFERENCES searches (id) ON DELETE CASCADE,
    username     TEXT    NOT NULL,
    free_slot    INTEGER NOT NULL,
    upload_speed INTEGER NOT NULL,
    queue_length INTEGER NOT NULL DEFAULT 0,
    files        TEXT    NOT NULL, -- JSON array of orf_api::SharedFile
    locked_files TEXT    NOT NULL  -- JSON array of orf_api::SharedFile
);
CREATE INDEX search_responses_by_search ON search_responses (search_id);

-- Private messages (peer is the other party) and room messages (peer is the author).
CREATE TABLE messages (
    id        INTEGER PRIMARY KEY,
    kind      INTEGER NOT NULL CHECK (kind IN (0, 1)), -- 0 private, 1 room
    peer      TEXT    NOT NULL,
    room      TEXT,
    text      TEXT    NOT NULL,
    incoming  INTEGER NOT NULL,
    sent_at   INTEGER NOT NULL,
    server_id INTEGER,
    is_read   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX messages_private ON messages (kind, peer, id);
CREATE INDEX messages_room ON messages (kind, room, id);

CREATE TABLE events (
    id   INTEGER PRIMARY KEY,
    at   INTEGER NOT NULL,
    kind TEXT    NOT NULL,
    data TEXT    NOT NULL DEFAULT 'null' -- JSON
);
CREATE INDEX events_by_kind ON events (kind, id);

-- The user list: buddies and anyone else orf remembers.
CREATE TABLE users (
    username    TEXT PRIMARY KEY,
    buddy       INTEGER NOT NULL DEFAULT 0,
    note        TEXT    NOT NULL DEFAULT '',
    trusted     INTEGER NOT NULL DEFAULT 0,
    notify      INTEGER NOT NULL DEFAULT 0,
    prioritized INTEGER NOT NULL DEFAULT 0,
    last_seen   INTEGER,
    country     TEXT
);

-- Bans, ignores and IP lists. IP values are an address, a `*` pattern or a CIDR.
CREATE TABLE blocklist (
    kind     INTEGER NOT NULL, -- see store::ListKind
    value    TEXT    NOT NULL,
    reason   TEXT    NOT NULL DEFAULT '',
    added_at INTEGER NOT NULL,
    PRIMARY KEY (kind, value)
);

CREATE TABLE wishlist (
    query         TEXT PRIMARY KEY,
    added_at      INTEGER NOT NULL,
    last_searched INTEGER,
    enabled       INTEGER NOT NULL DEFAULT 1
);

-- What the scanner found, per share root.
CREATE TABLE share_roots (
    id    INTEGER PRIMARY KEY,
    name  TEXT NOT NULL UNIQUE, -- the virtual top-level folder peers see
    path  TEXT NOT NULL UNIQUE,
    level INTEGER NOT NULL DEFAULT 0 -- 0 public, 1 buddy, 2 trusted
);

CREATE TABLE shared_files (
    root_id     INTEGER NOT NULL REFERENCES share_roots (id) ON DELETE CASCADE,
    rel_path    TEXT    NOT NULL, -- below the root, `/` separated
    size        INTEGER NOT NULL,
    mtime       INTEGER NOT NULL, -- seconds since the epoch
    bitrate     INTEGER,
    duration    INTEGER,
    sample_rate INTEGER,
    bit_depth   INTEGER,
    vbr         INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (root_id, rel_path)
) WITHOUT ROWID;
