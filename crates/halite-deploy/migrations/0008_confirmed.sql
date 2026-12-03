-- When each session last passed a second-factor check: signing in with the authenticator
-- code, or through Halite ID (its auth_time), or confirming again later. Skipping a
-- chain's gates (epic E7) needs one within the last few minutes.
ALTER TABLE sessions ADD COLUMN confirmed_at BIGINT NOT NULL DEFAULT 0; -- 0: never
-- A Halite ID round trip that only confirms the signed-in person again (prompt=login):
-- the session to update, by its token hash. The callback arrives without the session
-- cookie (it's SameSite=Strict), so the session is remembered here.
ALTER TABLE oidc_pending ADD COLUMN again_session TEXT NOT NULL DEFAULT ''; -- '': a sign-in
