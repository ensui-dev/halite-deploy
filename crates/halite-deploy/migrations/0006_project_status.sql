-- The last status each project's script reported (`status --json`, epic E7 story S4a),
-- asked for from the dashboard or before a promotion. `error` is set when no report came.
CREATE TABLE project_status (
    project_id BIGINT PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    checked_at BIGINT NOT NULL,
    healthy BOOLEAN,
    live TEXT,
    previous TEXT,
    services TEXT NOT NULL DEFAULT '{}',
    error TEXT
);
