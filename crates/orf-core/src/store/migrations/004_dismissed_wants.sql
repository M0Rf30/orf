-- Child wants (releases of a followed artist, loved tracks of a followed user) the user
-- removed, so that the next check of the feed does not add them again.
CREATE TABLE dismissed_wants (
    kind   TEXT NOT NULL,
    target TEXT NOT NULL,
    PRIMARY KEY (kind, target)
);
