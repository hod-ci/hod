-- no-transaction
-- A branch's newest runs in a project, for history bars and the ref filter (design/ui.md, section 5). Alone in its file and outside a
-- transaction so it can be built CONCURRENTLY, as in
-- 20261130000003_session_users_index.sql.
-- squawk-ignore ban-concurrent-index-creation-in-transaction, require-lock-timeout
CREATE INDEX CONCURRENTLY runs_project_ref_recent ON runs (org_id, project_id, ref, id DESC);
