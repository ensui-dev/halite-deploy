-- Servers running halite-agent. An agent is recognised by its current certificate's
-- SHA-256 fingerprint; enrolling again or renewing replaces it, so older certificates
-- stop working at once. Times are Unix seconds (UTC).
CREATE TABLE agents (
    id                INTEGER PRIMARY KEY,
    name              TEXT NOT NULL UNIQUE,
    created_at        INTEGER NOT NULL,
    enrolled_at       INTEGER,
    cert_fingerprint  TEXT UNIQUE,
    cert_serial       TEXT,
    cert_not_after    INTEGER,
    revoked_at        INTEGER,
    last_seen_at      INTEGER,
    last_address      TEXT,
    agent_version     TEXT,
    projects          TEXT NOT NULL DEFAULT '[]'
) STRICT;

-- One-time enrolment tokens, stored only as SHA-256 hashes.
CREATE TABLE enrolment_tokens (
    token_hash  TEXT PRIMARY KEY NOT NULL,
    agent_id    INTEGER NOT NULL REFERENCES agents (id) ON DELETE CASCADE,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    used_at     INTEGER,
    used_from   TEXT
) STRICT;
CREATE INDEX enrolment_tokens_agent ON enrolment_tokens (agent_id);
