-- Gates between a chain's stages (epic E7, story S4b, decision D68). A version moves from
-- one stage to the next by promotion, once it's live and healthy on the stage before, the
-- chain's minimum time has passed since its deploy there, and someone with at least the
-- chain's approver role has approved it for the next stage.
ALTER TABLE chains
    ADD COLUMN approver_role TEXT NOT NULL DEFAULT 'admin' CHECK (approver_role IN ('admin', 'deployer')),
    ADD COLUMN min_hours INTEGER NOT NULL DEFAULT 0 CHECK (min_hours BETWEEN 0 AND 720);

-- One approval per version and stage it may be promoted to. Approving and promoting are
-- separate steps, each audited; the same person may do both.
CREATE TABLE approvals (
    project_id   BIGINT NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    version      TEXT NOT NULL,
    approved_by  TEXT NOT NULL,
    approved_at  BIGINT NOT NULL,
    PRIMARY KEY (project_id, version)
);
