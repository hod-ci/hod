-- no-transaction
-- Substring search over run titles (design/ui.md, section 5). Alone in its file and outside a
-- transaction so it can be built CONCURRENTLY, as in
-- 20261130000003_session_users_index.sql.
-- squawk-ignore ban-concurrent-index-creation-in-transaction, require-lock-timeout
CREATE INDEX CONCURRENTLY runs_title_trgm ON runs USING gin (title gin_trgm_ops);
