-- no-transaction
-- Substring search over run refs (design/ui.md, section 5): the run text
-- filter ORs the ref with the title, so both need a trigram index for the
-- planner to use either. Alone in its file and outside a transaction so it
-- can be built CONCURRENTLY, as in 20261130000003_session_users_index.sql.
-- squawk-ignore ban-concurrent-index-creation-in-transaction, require-lock-timeout
CREATE INDEX CONCURRENTLY runs_ref_trgm ON runs USING gin (ref gin_trgm_ops);
