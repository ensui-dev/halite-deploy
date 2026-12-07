-- halite-agent became halite-host (suite decision D106): the servers' table and every column,
-- index, constraint and sequence named after it follow. Data is unchanged. Audit entries keep
-- the actors and actions they were recorded with (the log is append-only); the app shows
-- old `agent:` actors and `agent.` actions under their new names.
ALTER TABLE agents RENAME TO hosts;
ALTER TABLE hosts RENAME COLUMN agent_version TO host_version;
ALTER TABLE enrolment_tokens RENAME COLUMN agent_id TO host_id;
ALTER TABLE jobs RENAME COLUMN agent_id TO host_id;
ALTER TABLE projects RENAME COLUMN agent_id TO host_id;
ALTER TABLE projects RENAME COLUMN agent_project TO host_project;

DO $$
DECLARE r record;
BEGIN
    FOR r IN
        SELECT c.conname AS old, t.relname AS tbl FROM pg_constraint c
        JOIN pg_class t ON t.oid = c.conrelid
        JOIN pg_namespace n ON n.oid = t.relnamespace
        WHERE n.nspname = current_schema() AND c.conname LIKE '%agent%'
    LOOP
        EXECUTE format('ALTER TABLE %I RENAME CONSTRAINT %I TO %I', r.tbl, r.old, replace(r.old, 'agent', 'host'));
    END LOOP;
    FOR r IN
        SELECT c.relname AS old, c.relkind AS kind FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        WHERE n.nspname = current_schema() AND c.relkind IN ('i', 'S') AND c.relname LIKE '%agent%'
    LOOP
        IF r.kind = 'S' THEN
            EXECUTE format('ALTER SEQUENCE %I RENAME TO %I', r.old, replace(r.old, 'agent', 'host'));
        ELSE
            EXECUTE format('ALTER INDEX %I RENAME TO %I', r.old, replace(r.old, 'agent', 'host'));
        END IF;
    END LOOP;
END $$;
