-- Registration tokens through the admin API (ADR-0013, phase 7). The
-- server's configured token (KILN_RUNNER_TOKEN) is replaced on every start;
-- tokens created through the API are kept.
ALTER TABLE registration_tokens
    ADD COLUMN source text NOT NULL DEFAULT 'api' CHECK (source IN ('config', 'api'));
UPDATE registration_tokens SET source = 'config' WHERE NOT one_time;

CREATE INDEX registration_tokens_by_org ON registration_tokens (org_id, created_at);
