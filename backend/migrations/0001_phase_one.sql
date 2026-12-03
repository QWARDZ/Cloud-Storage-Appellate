CREATE TABLE members (
    id TEXT PRIMARY KEY NOT NULL,
    full_name TEXT NOT NULL,
    lookup_key TEXT NOT NULL UNIQUE,
    pin_hash TEXT,
    failed_attempts INTEGER NOT NULL DEFAULT 0 CHECK (failed_attempts BETWEEN 0 AND 2),
    next_allowed_attempt INTEGER NOT NULL DEFAULT 0
) STRICT;

CREATE TABLE folder_sessions (
    token_hash BLOB PRIMARY KEY NOT NULL CHECK (length(token_hash) = 32),
    member_id TEXT NOT NULL REFERENCES members(id),
    expires_at INTEGER NOT NULL,
    locked_at INTEGER
) STRICT;

INSERT INTO members (id, full_name, lookup_key) VALUES
    ('pilot-avery-tan', 'Avery Tan', 'avery tan'),
    ('pilot-jordan-lim', 'Jordan Lim', 'jordan lim');
