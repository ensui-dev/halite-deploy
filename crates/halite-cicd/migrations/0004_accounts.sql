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
