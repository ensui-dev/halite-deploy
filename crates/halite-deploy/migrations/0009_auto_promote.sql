-- Auto-promote (epic E7, story S4d, decisions D64 and the owner's 2026-12-03 answer): a
-- chain that promotes a version to the next stage by itself once the gates other than
-- approval pass. Off by default; turning it on needs a recent second factor. Never for a
-- major version.
ALTER TABLE chains ADD COLUMN auto_promote BOOLEAN NOT NULL DEFAULT false;
