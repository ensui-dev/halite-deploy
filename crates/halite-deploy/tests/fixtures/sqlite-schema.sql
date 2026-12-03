-- The SQLite schema Halite CI/CD had before PostgreSQL (migrations 0001-0010 up to v0.2.1),
-- for testing migrate-from-sqlite.
-- Key-value settings of this control plane (schema version, installation id, ...).
CREATE TABLE settings (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
) STRICT;

INSERT INTO settings (key, value) VALUES ('created_at', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'));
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
-- Deploys and rollbacks. IDs are never reused (AUTOINCREMENT): agents remember finished
-- job IDs and answer repeats from their record.
--   sent      the command was handed to the agent's connection
--   running   the first output line arrived
--   lost      the connection dropped while sent or running (the agent reports the
--             result after it reconnects, which resolves it)
--   succeeded | failed | rejected | busy | broken   how it ended (the agent's outcome)
CREATE TABLE jobs (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id      INTEGER NOT NULL REFERENCES agents (id),
    project       TEXT NOT NULL,
    action        TEXT NOT NULL CHECK (action IN ('deploy', 'rollback')),
    version       TEXT,
    major         INTEGER NOT NULL DEFAULT 0,
    requested_by  TEXT NOT NULL,
    state         TEXT NOT NULL CHECK (state IN ('sent', 'running', 'lost', 'succeeded', 'failed', 'rejected', 'busy', 'broken')),
    message       TEXT,
    live          TEXT,
    previous      TEXT,
    created_at    INTEGER NOT NULL,
    started_at    INTEGER,
    finished_at   INTEGER,
    duration_ms   INTEGER
) STRICT;

-- At most one unfinished job per project on an agent (a lost job may still be running).
CREATE UNIQUE INDEX jobs_one_active ON jobs (agent_id, project) WHERE state IN ('sent', 'running', 'lost');
CREATE INDEX jobs_by_project ON jobs (agent_id, project, id);

-- Output lines, numbered by the agent. Capped per job (see jobs.rs).
CREATE TABLE job_logs (
    job_id       INTEGER NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    seq          INTEGER NOT NULL,
    stream       TEXT NOT NULL CHECK (stream IN ('stdout', 'stderr')),
    line         TEXT NOT NULL,
    received_at  INTEGER NOT NULL,
    PRIMARY KEY (job_id, seq)
) STRICT;
-- People who use the dashboard. Passwords are Argon2id hashes; TOTP secrets are base32.
-- A user without a password or TOTP secret still has to complete setup.
CREATE TABLE users (
    id              INTEGER PRIMARY KEY,
    login           TEXT NOT NULL UNIQUE,
    role            TEXT NOT NULL CHECK (role IN ('admin', 'deployer', 'viewer')),
    password_hash   TEXT,
    totp_secret     TEXT,
    totp_last_step  INTEGER,
    created_at      INTEGER NOT NULL,
    disabled_at     INTEGER
) STRICT;

-- One-time setup links (set password and two-factor), stored as SHA-256 hashes.
CREATE TABLE user_setups (
    token_hash  TEXT PRIMARY KEY NOT NULL,
    user_id     INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    created_at  INTEGER NOT NULL,
    expires_at  INTEGER NOT NULL,
    used_at     INTEGER
) STRICT;

-- Sessions, stored as SHA-256 hashes of the cookie. 'password' sessions have passed the
-- password step and wait for the code; 'full' sessions are signed in.
CREATE TABLE sessions (
    token_hash    TEXT PRIMARY KEY NOT NULL,
    user_id       INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    stage         TEXT NOT NULL CHECK (stage IN ('password', 'full')),
    csrf          TEXT NOT NULL,
    created_at    INTEGER NOT NULL,
    last_seen_at  INTEGER NOT NULL,
    expires_at    INTEGER NOT NULL,
    address       TEXT,
    user_agent    TEXT
) STRICT;
CREATE INDEX sessions_by_user ON sessions (user_id);
-- Security-relevant events, append-only: the triggers refuse every UPDATE and DELETE,
-- so nothing recorded can be changed or removed through the application or SQL.
CREATE TABLE audit_log (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    at       INTEGER NOT NULL,
    actor    TEXT NOT NULL,
    action   TEXT NOT NULL,
    target   TEXT,
    outcome  TEXT NOT NULL CHECK (outcome IN ('ok', 'denied', 'failed')),
    address  TEXT,
    detail   TEXT
) STRICT;
CREATE INDEX audit_by_time ON audit_log (at);

CREATE TRIGGER audit_log_no_update BEFORE UPDATE ON audit_log
BEGIN
    SELECT RAISE(ABORT, 'the audit log is append-only');
END;

CREATE TRIGGER audit_log_no_delete BEFORE DELETE ON audit_log
BEGIN
    SELECT RAISE(ABORT, 'the audit log is append-only');
END;
-- Projects as the dashboard knows them: a name, the agent that runs it and the project's
-- name in that agent's configuration (the same app can live on several servers, e.g.
-- vclubroom-staging and vclubroom-prod), and the image repositories its versions come
-- from (read in E4-S4).
CREATE TABLE projects (
    id             INTEGER PRIMARY KEY,
    name           TEXT NOT NULL UNIQUE,
    agent_id       INTEGER NOT NULL REFERENCES agents (id),
    agent_project  TEXT NOT NULL,
    images         TEXT NOT NULL DEFAULT '[]',
    created_at     INTEGER NOT NULL,
    UNIQUE (agent_id, agent_project)
) STRICT;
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
-- An admin can give up on a lost job whose agent never reported back (it frees the
-- project for new jobs; the agent's own lock still refuses overlapping runs). Such a job
-- ends as 'broken' with who abandoned it.
ALTER TABLE jobs ADD COLUMN abandoned_by TEXT;
-- Signing in through Halite ID (E5-S4). An account is tied to its Halite ID subject (the
-- stable `sub` claim) the first time it signs in that way; accounts created by Halite ID
-- sign-ins have no password or authenticator of their own.
ALTER TABLE users ADD COLUMN oidc_subject TEXT;
CREATE UNIQUE INDEX users_by_oidc_subject ON users (oidc_subject) WHERE oidc_subject IS NOT NULL;

-- Sign-ins started at /auth/start, finished at /auth/callback within 10 minutes. Keyed by
-- the random `state`, which the browser also holds in a short-lived cookie.
CREATE TABLE oidc_pending (
    state       TEXT PRIMARY KEY NOT NULL,
    nonce       TEXT NOT NULL,
    verifier    TEXT NOT NULL,
    next        TEXT NOT NULL,
    started_at  INTEGER NOT NULL
) STRICT;
-- The owner (decided 2026-11-29): one admin above the others. Only the owner makes or
-- demotes admins, and disables or resets them; admins manage everyone else. Exactly one
-- owner once there's an admin; ownership moves only by the owner's own action or on the
-- server's command line. The oldest active admin becomes the owner.
ALTER TABLE users ADD COLUMN is_owner INTEGER NOT NULL DEFAULT 0;
CREATE UNIQUE INDEX users_one_owner ON users (is_owner) WHERE is_owner = 1;
UPDATE users SET is_owner = 1
WHERE id = (SELECT id FROM users WHERE role = 'admin' AND disabled_at IS NULL ORDER BY created_at, id LIMIT 1);
