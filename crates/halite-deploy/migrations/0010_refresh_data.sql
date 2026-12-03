-- Refreshing a chain stage from production (epic E7, story S5b, decisions D64, D79, D80):
-- the version, then optionally the data, exported by production's script and imported by
-- the stage's script. Halite Deploy never holds the data, only the export's reference.

-- Per chain: copying data at all (off by default), and copies that aren't scrubbed of
-- personal data (a separate setting; QA is then protected like production). Turning
-- either on needs a recent second factor.
ALTER TABLE chains
    ADD COLUMN copy_data BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN unscrubbed_data BOOLEAN NOT NULL DEFAULT false;

-- The projects each agent declares with `refresh_data = true`, from its hello.
ALTER TABLE agents ADD COLUMN refresh_data TEXT NOT NULL DEFAULT '[]';

-- Jobs can be data exports and imports; an export's result names where the copy is.
ALTER TABLE jobs DROP CONSTRAINT jobs_action_check;
ALTER TABLE jobs ADD CONSTRAINT jobs_action_check CHECK (action IN ('deploy', 'rollback', 'export', 'import'));
ALTER TABLE jobs
    ADD COLUMN export_reference TEXT NOT NULL DEFAULT '',
    ADD COLUMN export_scrubbed BOOLEAN NOT NULL DEFAULT false;

-- One refresh: the stage it refreshes, from which stage, and the jobs it ran in order.
CREATE TABLE refreshes (
    id           BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    chain_id     BIGINT NOT NULL REFERENCES chains (id) ON DELETE CASCADE,
    target_id    BIGINT NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    source_id    BIGINT NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    requested_by TEXT NOT NULL,
    state        TEXT NOT NULL CHECK (state IN ('running', 'succeeded', 'failed')),
    step         TEXT NOT NULL CHECK (step IN ('version', 'export', 'import', 'done')),
    version      TEXT,
    deploy_job   BIGINT,
    export_job   BIGINT,
    import_job   BIGINT,
    message      TEXT,
    created_at   BIGINT NOT NULL,
    finished_at  BIGINT
);
CREATE INDEX refreshes_by_target ON refreshes (target_id, id);
