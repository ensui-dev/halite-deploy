-- Credentials for private registries, sealed with the data directory's secret key.
CREATE TABLE registry_credentials (
    host        TEXT PRIMARY KEY NOT NULL,
    username    TEXT NOT NULL,
    secret      BLOB NOT NULL,
    updated_at  INTEGER NOT NULL
) STRICT;

-- The last version list read from the registry per project (or why it failed).
CREATE TABLE version_cache (
    project_id  INTEGER PRIMARY KEY NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    versions    TEXT NOT NULL DEFAULT '[]',
    error       TEXT,
    fetched_at  INTEGER NOT NULL
) STRICT;

-- Each project's registry-webhook secret, sealed (signatures are checked with it).
ALTER TABLE projects ADD COLUMN webhook_secret BLOB;
