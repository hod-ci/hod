-- no-transaction
-- The audit log filtered by action (design/auth.md, phase A4). Alone in its
-- file and outside a transaction so it can be built CONCURRENTLY, as in
-- 20261130000003_session_users_index.sql.
-- squawk-ignore ban-concurrent-index-creation-in-transaction, require-lock-timeout
CREATE INDEX CONCURRENTLY audit_events_by_action ON audit_events (org_id, action, id);
