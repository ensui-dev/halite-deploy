-- Changelogs (epic E8, story S2; D85 to D93): one per chain, shared by its stages, or one
-- per project outside a chain. Releases are uploaded from CI by halite-changelog with an
-- upload token that belongs to the changelog.
CREATE TABLE changelogs (
    id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    -- Its address name (`/p/{slug}/changelog`, `/api/v1/changelogs/{slug}`).
    slug        TEXT NOT NULL UNIQUE,
    -- The chain it belongs to, or the project outside a chain. A changelog left without
    -- either (its chain was removed) stays readable.
    chain_id    BIGINT UNIQUE REFERENCES chains (id) ON DELETE SET NULL,
    project_id  BIGINT UNIQUE REFERENCES projects (id) ON DELETE SET NULL,
    created_at  BIGINT NOT NULL,
    CHECK (chain_id IS NULL OR project_id IS NULL)
);

CREATE TABLE changelog_releases (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    changelog_id  BIGINT NOT NULL REFERENCES changelogs (id) ON DELETE CASCADE,
    version       TEXT NOT NULL,
    -- The release as halite-changelog sent it (JSON format 1), checked on upload.
    release       TEXT NOT NULL,
    entries       INTEGER NOT NULL,
    breaking      INTEGER NOT NULL,
    -- The upload token's name.
    uploaded_by   TEXT NOT NULL,
    uploaded_at   BIGINT NOT NULL,
    -- Set when an admin reopens a published version so CI may upload it again.
    reopened_at   BIGINT,
    UNIQUE (changelog_id, version)
);

CREATE TABLE changelog_tokens (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    changelog_id  BIGINT NOT NULL REFERENCES changelogs (id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    kind          TEXT NOT NULL CHECK (kind IN ('upload', 'read')),
    token_hash    TEXT NOT NULL UNIQUE,
    created_by    TEXT NOT NULL,
    created_at    BIGINT NOT NULL,
    expires_at    BIGINT,
    last_used_at  BIGINT,
    revoked_at    BIGINT
);
CREATE UNIQUE INDEX changelog_tokens_live_name ON changelog_tokens (changelog_id, kind, name)
    WHERE revoked_at IS NULL;

CREATE TABLE changelog_upload_failures (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    changelog_id  BIGINT NOT NULL REFERENCES changelogs (id) ON DELETE CASCADE,
    version       TEXT NOT NULL,
    reason        TEXT NOT NULL,
    at            BIGINT NOT NULL
);
CREATE INDEX changelog_upload_failures_recent ON changelog_upload_failures (changelog_id, id DESC);
