-- Forges (walking-skeleton.md, phase 5; docs/design/forges.md): webhook
-- deliveries in, commit statuses out.

-- A run whose repository is on the configured forge reports commit statuses
-- there: the forge kind and the repository's owner/name on it.
ALTER TABLE runs
    ADD COLUMN forge text,
    ADD COLUMN forge_repo text,
    ADD CONSTRAINT runs_forge_repo CHECK ((forge IS NULL) = (forge_repo IS NULL));

-- Every webhook delivery, stored before it is answered (the forge doesn't
-- wait long or retry) and processed in the background. pending → done
-- (a run started), ignored (nothing to do) or failed.
CREATE TABLE webhook_deliveries (
    org_id           uuid NOT NULL REFERENCES orgs (id),
    id               uuid NOT NULL,
    forge            text NOT NULL,
    -- The forge's ID for the delivery; a redelivery repeats it.
    delivery_id      text NOT NULL,
    event            text NOT NULL,
    -- What the payload is about, for people; empty when it isn't parsed.
    ref              text NOT NULL DEFAULT '',
    sha              text NOT NULL DEFAULT '',
    body             bytea NOT NULL,
    status           text NOT NULL CHECK (status IN ('pending', 'done', 'ignored', 'failed')),
    reason           text NOT NULL DEFAULT '',
    run_id           uuid,
    -- Processing attempts; a fetch that fails is retried with backoff.
    attempts         integer NOT NULL DEFAULT 0,
    next_attempt_at  timestamptz NOT NULL DEFAULT now(),
    received_at      timestamptz NOT NULL DEFAULT now(),
    finished_at      timestamptz,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, forge, delivery_id),
    FOREIGN KEY (org_id, run_id) REFERENCES runs (org_id, id),
    CHECK ((status = 'done') = (run_id IS NOT NULL))
);
CREATE INDEX webhook_deliveries_pending ON webhook_deliveries (received_at)
    WHERE status = 'pending';
CREATE INDEX webhook_deliveries_by_org ON webhook_deliveries (org_id, received_at DESC);

-- The commit status Kiln wants the forge to show, one row per run and
-- context (`kiln/<job>`, or `kiln` when the pipeline couldn't start). Every
-- change bumps `version`; the sender posts the newest version and records
-- it in `sent_version`, so bursts of changes collapse into one post.
CREATE TABLE commit_statuses (
    org_id           uuid NOT NULL REFERENCES orgs (id),
    id               uuid NOT NULL,
    -- The run, or NULL for a pipeline that never became a run.
    run_id           uuid,
    -- Rows without a run are keyed by the delivery they came from.
    delivery_id      uuid,
    context          text NOT NULL,
    forge            text NOT NULL,
    forge_repo       text NOT NULL,
    sha              text NOT NULL,
    state            text NOT NULL CHECK (state IN ('pending', 'success', 'failure', 'error', 'skipped')),
    description      text NOT NULL,
    target_url       text NOT NULL,
    version          bigint NOT NULL DEFAULT 1,
    sent_version     bigint NOT NULL DEFAULT 0,
    attempts         integer NOT NULL DEFAULT 0,
    next_attempt_at  timestamptz NOT NULL DEFAULT now(),
    last_error       text NOT NULL DEFAULT '',
    created_at       timestamptz NOT NULL DEFAULT now(),
    updated_at       timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id),
    FOREIGN KEY (org_id, run_id) REFERENCES runs (org_id, id),
    FOREIGN KEY (org_id, delivery_id) REFERENCES webhook_deliveries (org_id, id),
    CHECK ((run_id IS NULL) <> (delivery_id IS NULL))
);
CREATE UNIQUE INDEX commit_statuses_run ON commit_statuses (org_id, run_id, context)
    WHERE run_id IS NOT NULL;
CREATE UNIQUE INDEX commit_statuses_delivery ON commit_statuses (org_id, delivery_id, context)
    WHERE delivery_id IS NOT NULL;
CREATE INDEX commit_statuses_unsent ON commit_statuses (next_attempt_at)
    WHERE version > sent_version;
