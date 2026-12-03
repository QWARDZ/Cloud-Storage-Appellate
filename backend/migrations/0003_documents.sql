CREATE TABLE documents (
    id TEXT PRIMARY KEY NOT NULL,
    member_id TEXT NOT NULL REFERENCES members(id),
    name TEXT NOT NULL,
    name_key TEXT NOT NULL,
    object_key TEXT NOT NULL UNIQUE,
    storage TEXT NOT NULL CHECK (storage IN ('disk', 'r2')),
    size INTEGER NOT NULL CHECK (size BETWEEN 0 AND 1000000000),
    media_type TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 1 CHECK (revision > 0),
    uploaded_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    trashed_at INTEGER,
    UNIQUE (member_id, id)
);

CREATE UNIQUE INDEX documents_active_name
    ON documents (member_id, name_key) WHERE trashed_at IS NULL;

CREATE TABLE uploads (
    id TEXT PRIMARY KEY NOT NULL,
    member_id TEXT NOT NULL REFERENCES members(id),
    target TEXT,
    target_revision INTEGER,
    name TEXT NOT NULL,
    name_key TEXT NOT NULL,
    size INTEGER NOT NULL CHECK (size BETWEEN 0 AND 1000000000),
    media_type TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    storage TEXT NOT NULL CHECK (storage IN ('disk', 'r2')),
    multipart_id TEXT,
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'published', 'discarded')),
    expires_at INTEGER NOT NULL,
    CHECK ((target IS NULL) = (target_revision IS NULL)),
    CHECK (storage = 'r2' OR multipart_id IS NULL),
    FOREIGN KEY (member_id, target) REFERENCES documents(member_id, id)
);

CREATE INDEX uploads_by_folder ON uploads (member_id, expires_at) WHERE status = 'pending';

CREATE TABLE upload_parts (
    upload_id TEXT NOT NULL REFERENCES uploads(id) ON DELETE CASCADE,
    number INTEGER NOT NULL CHECK (number BETWEEN 1 AND 120),
    PRIMARY KEY (upload_id, number)
);
