-- no-transaction
-- The login codes a user made, for deleting them with the user
-- (docs/design/auth.md, section 2). Alone in the file, like
-- session_users_index: CONCURRENTLY can't run in a transaction, so the
-- file can't SET lock_timeout first; its SHARE UPDATE EXCLUSIVE lock
-- blocks no reads or writes.
-- squawk-ignore ban-concurrent-index-creation-in-transaction, require-lock-timeout
CREATE INDEX CONCURRENTLY ui_login_codes_by_user ON ui_login_codes (user_id);
