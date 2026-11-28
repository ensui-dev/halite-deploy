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
