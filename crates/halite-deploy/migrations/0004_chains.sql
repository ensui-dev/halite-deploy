-- Deployment chains (epic E7, decision D64): projects in order, e.g. QA then production.
-- A new version deploys to the first stage and moves on to the next one through the
-- chain's gates (later stories). A project is in at most one chain, and a project in a
-- chain can't be removed until the chain is.
CREATE TABLE chains (
    id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name        TEXT NOT NULL UNIQUE,
    created_at  BIGINT NOT NULL
);

CREATE TABLE chain_stages (
    chain_id    BIGINT NOT NULL REFERENCES chains (id) ON DELETE CASCADE,
    position    INTEGER NOT NULL CHECK (position >= 0),
    project_id  BIGINT NOT NULL UNIQUE REFERENCES projects (id) ON DELETE RESTRICT,
    PRIMARY KEY (chain_id, position)
);
