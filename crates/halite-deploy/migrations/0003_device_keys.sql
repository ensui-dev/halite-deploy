-- Signed actions from the Halite app (story CICD-B, decision D40): each phone registers a
-- P-256 key kept in its secure hardware; deploys, rollbacks and abandons from the app
-- carry a signature by that key over the request and a one-time nonce.
CREATE TABLE device_keys (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    key_id        TEXT NOT NULL UNIQUE,
    user_id       BIGINT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    name          TEXT NOT NULL,
    public_key    BYTEA NOT NULL,
    created_at    BIGINT NOT NULL,
    last_used_at  BIGINT,
    revoked_at    BIGINT
);
CREATE INDEX device_keys_by_user ON device_keys (user_id);

-- One-time nonces for signed requests (60 seconds).
CREATE TABLE api_nonces (
    nonce       TEXT PRIMARY KEY,
    user_id     BIGINT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    expires_at  BIGINT NOT NULL
);

-- Answers to signed requests by idempotency key (24 hours), so a retry isn't done twice.
CREATE TABLE api_idempotency (
    user_id       BIGINT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    key           TEXT NOT NULL,
    request_hash  TEXT NOT NULL,
    status        INTEGER NOT NULL,
    body          TEXT NOT NULL,
    created_at    BIGINT NOT NULL,
    PRIMARY KEY (user_id, key)
);
