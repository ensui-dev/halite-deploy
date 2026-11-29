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
