-- Candidate versions (vX.Y.Z-rc.N, epic E7 story S2): the projects each agent declares
-- with `release_candidates = true`, as reported in its hello (a JSON array of names).
ALTER TABLE agents ADD COLUMN candidates TEXT NOT NULL DEFAULT '[]';
