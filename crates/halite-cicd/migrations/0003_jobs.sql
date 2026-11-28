-- Deploys and rollbacks. IDs are never reused (AUTOINCREMENT): agents remember finished
-- job IDs and answer repeats from their record.
--   sent      the command was handed to the agent's connection
--   running   the first output line arrived
--   lost      the connection dropped while sent or running (the agent reports the
--             result after it reconnects, which resolves it)
--   succeeded | failed | rejected | busy | broken   how it ended (the agent's outcome)
CREATE TABLE jobs (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    agent_id      INTEGER NOT NULL REFERENCES agents (id),
    project       TEXT NOT NULL,
    action        TEXT NOT NULL CHECK (action IN ('deploy', 'rollback')),
    version       TEXT,
    major         INTEGER NOT NULL DEFAULT 0,
    requested_by  TEXT NOT NULL,
    state         TEXT NOT NULL CHECK (state IN ('sent', 'running', 'lost', 'succeeded', 'failed', 'rejected', 'busy', 'broken')),
    message       TEXT,
    live          TEXT,
    previous      TEXT,
    created_at    INTEGER NOT NULL,
    started_at    INTEGER,
    finished_at   INTEGER,
    duration_ms   INTEGER
) STRICT;

-- At most one unfinished job per project on an agent (a lost job may still be running).
CREATE UNIQUE INDEX jobs_one_active ON jobs (agent_id, project) WHERE state IN ('sent', 'running', 'lost');
CREATE INDEX jobs_by_project ON jobs (agent_id, project, id);

-- Output lines, numbered by the agent. Capped per job (see jobs.rs).
CREATE TABLE job_logs (
    job_id       INTEGER NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    seq          INTEGER NOT NULL,
    stream       TEXT NOT NULL CHECK (stream IN ('stdout', 'stderr')),
    line         TEXT NOT NULL,
    received_at  INTEGER NOT NULL,
    PRIMARY KEY (job_id, seq)
) STRICT;
