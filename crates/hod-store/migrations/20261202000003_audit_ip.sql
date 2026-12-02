-- The client's IP address on audit events (design/public-exposure.md,
-- section 1): the peer, or what a trusted proxy reported. NULL when unknown
-- and on rows from before it was recorded. Personal data under the GDPR.
SET LOCAL lock_timeout = '5s';

ALTER TABLE audit_events ADD COLUMN ip inet;

COMMENT ON COLUMN audit_events.ip IS 'The client''s IP address, behind trusted proxies; NULL when unknown';
