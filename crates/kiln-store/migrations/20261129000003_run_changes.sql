-- Announces every change to a run or one of its jobs on kiln_runs, with
-- '<org id> <run id>' as the payload, for live views (ui.md section 4).
-- Every update of runs and jobs adds one to `version`, so a changed version
-- is a change worth showing. Postgres folds identical notifications in one
-- transaction, so a transaction that touches a run and its jobs announces
-- the run once, at commit, and nothing on rollback. A trigger rather than
-- calls in code: runs and jobs are written from many places (RunTx and the
-- lease queries), and a trigger can't miss one.
SET LOCAL lock_timeout = '5s';

CREATE FUNCTION kiln_notify_run() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    -- Separate statements: PL/pgSQL plans a statement when it first runs
    -- it, and `runs` rows have no run_id.
    IF TG_TABLE_NAME = 'runs' THEN
        PERFORM pg_notify('kiln_runs', NEW.org_id::text || ' ' || NEW.id::text);
    ELSE
        PERFORM pg_notify('kiln_runs', NEW.org_id::text || ' ' || NEW.run_id::text);
    END IF;
    RETURN NULL;
END
$$;

CREATE TRIGGER runs_notify_insert AFTER INSERT ON runs
    FOR EACH ROW EXECUTE FUNCTION kiln_notify_run();
CREATE TRIGGER runs_notify_update AFTER UPDATE OF version ON runs
    FOR EACH ROW WHEN (NEW.version IS DISTINCT FROM OLD.version)
    EXECUTE FUNCTION kiln_notify_run();
CREATE TRIGGER jobs_notify_insert AFTER INSERT ON jobs
    FOR EACH ROW EXECUTE FUNCTION kiln_notify_run();
CREATE TRIGGER jobs_notify_update AFTER UPDATE OF version ON jobs
    FOR EACH ROW WHEN (NEW.version IS DISTINCT FROM OLD.version)
    EXECUTE FUNCTION kiln_notify_run();
