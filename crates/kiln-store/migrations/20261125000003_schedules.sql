-- Schedules (docs/design/scheduling.md, ADR-0017): created through the API,
-- not in git. The server fires each due slot once, across servers.
SET LOCAL lock_timeout = '5s';

CREATE TABLE schedules (
    org_id           uuid NOT NULL,
    id               uuid NOT NULL DEFAULT uuidv7(),
    project_id       uuid NOT NULL,
    name             text NOT NULL,
    -- As written, `H` included; the server expands it when it computes
    -- fire times.
    cron             text NOT NULL,
    -- An IANA time zone name.
    timezone         text NOT NULL DEFAULT 'UTC',
    -- Empty: the project's default branch when the slot fires.
    branch           text NOT NULL DEFAULT '',
    overlap          text NOT NULL DEFAULT 'skip'
        CHECK (overlap IN ('skip', 'buffer_one', 'buffer_all', 'cancel_other', 'allow')),
    -- How late a slot may still fire, after downtime or failed fetches.
    catch_up_secs    integer NOT NULL DEFAULT 3600 CHECK (catch_up_secs >= 0),
    only_if_changed  boolean NOT NULL DEFAULT false,
    paused_at        timestamptz,
    -- The next slot. A paused schedule's is moved on when it resumes.
    next_fire_at     timestamptz NOT NULL,
    created_by       text NOT NULL,
    created_at       timestamptz NOT NULL DEFAULT now(),
    updated_at       timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, project_id, name),
    FOREIGN KEY (org_id, project_id) REFERENCES projects (org_id, id) ON DELETE CASCADE
);
CREATE INDEX schedules_due ON schedules (next_fire_at) WHERE paused_at IS NULL;

-- One row per slot a server handled: fired (pending, then done or failed),
-- or skipped with the reason. Missed slots share one skipped row.
CREATE TABLE schedule_fires (
    org_id           uuid NOT NULL,
    id               uuid NOT NULL DEFAULT uuidv7(),
    schedule_id      uuid NOT NULL,
    -- The slot. A run-now fire's is when it was asked for.
    scheduled_for    timestamptz NOT NULL,
    -- Started by hand (run now), not by the clock.
    manual           boolean NOT NULL DEFAULT false,
    status           text NOT NULL CHECK (status IN ('pending', 'done', 'skipped', 'failed')),
    reason           text NOT NULL DEFAULT '',
    run_id           uuid,
    attempts         integer NOT NULL DEFAULT 0,
    -- When a server may take it (again): a server that takes it moves this
    -- on, so another doesn't take it while the first fetches.
    next_attempt_at  timestamptz NOT NULL DEFAULT now(),
    created_at       timestamptz NOT NULL DEFAULT now(),
    finished_at      timestamptz,
    PRIMARY KEY (org_id, id),
    UNIQUE (org_id, schedule_id, scheduled_for),
    FOREIGN KEY (org_id, schedule_id) REFERENCES schedules (org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, run_id) REFERENCES runs (org_id, id) ON DELETE CASCADE,
    CHECK ((status = 'done') = (run_id IS NOT NULL))
);
CREATE INDEX schedule_fires_pending ON schedule_fires (next_attempt_at)
    WHERE status = 'pending';
CREATE INDEX schedule_fires_by_run ON schedule_fires (org_id, run_id)
    WHERE run_id IS NOT NULL;
