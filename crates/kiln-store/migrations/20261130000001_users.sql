-- Users, their roles in orgs and projects, public projects and the audit
-- log (docs/design/auth.md, section 2; ADR-0020). People are server-wide;
-- what they may do in an org comes from org_members and project_members.
SET LOCAL lock_timeout = '5s';

-- Not org data: a user can belong to several orgs.
CREATE TABLE users (
    id            uuid PRIMARY KEY DEFAULT uuidv7(),
    -- Shown in the UI and as a run's actor; not unique, not an identifier.
    name          text NOT NULL,
    -- For display and invitations only, never to find a user.
    email         text,
    -- May do anything in every org, like the admin token.
    server_admin  boolean NOT NULL DEFAULT false,
    created_at    timestamptz NOT NULL DEFAULT kiln_now(),
    -- A disabled user is treated as signed out everywhere.
    disabled_at   timestamptz
);

-- How a user signs in: one row per provider they linked. A user is found by
-- (issuer, subject), never by email or login (auth.md, section 2). Filled in
-- by sign-in (phase A2).
CREATE TABLE identities (
    -- The OIDC issuer, or the forge's URL for GitHub.
    issuer      text NOT NULL,
    -- The provider's stable ID for the user (OIDC `sub`, GitHub's numeric
    -- user ID).
    subject     text NOT NULL,
    user_id     uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    -- The provider's login, for display; it can change.
    login       text NOT NULL DEFAULT '',
    created_at  timestamptz NOT NULL DEFAULT kiln_now(),
    PRIMARY KEY (issuer, subject)
);
CREATE INDEX identities_by_user ON identities (user_id);

-- A user's role in an org.
CREATE TABLE org_members (
    org_id      uuid NOT NULL REFERENCES orgs (id),
    user_id     uuid NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    role        text NOT NULL CHECK (role IN ('owner', 'member', 'viewer')),
    -- 'manual': granted by a person; 'rule': written by the org's role rule
    -- at sign-in (phase A2), which only ever changes its own rows.
    source      text NOT NULL DEFAULT 'manual' CHECK (source IN ('manual', 'rule')),
    created_at  timestamptz NOT NULL DEFAULT kiln_now(),
    PRIMARY KEY (org_id, user_id)
);
CREATE INDEX org_members_by_user ON org_members (user_id);

-- A member's own role on a project, raising what the org gives them.
-- Leaving the org drops these with the membership.
CREATE TABLE project_members (
    org_id      uuid NOT NULL,
    project_id  uuid NOT NULL,
    user_id     uuid NOT NULL,
    role        text NOT NULL CHECK (role IN ('read', 'run', 'manage')),
    created_at  timestamptz NOT NULL DEFAULT kiln_now(),
    PRIMARY KEY (org_id, project_id, user_id),
    FOREIGN KEY (org_id, project_id) REFERENCES projects (org_id, id) ON DELETE CASCADE,
    FOREIGN KEY (org_id, user_id) REFERENCES org_members (org_id, user_id) ON DELETE CASCADE
);
CREATE INDEX project_members_by_user ON project_members (org_id, user_id);

-- The project role every member of the org gets.
ALTER TABLE orgs ADD COLUMN default_project_role text NOT NULL DEFAULT 'run'
    CHECK (default_project_role IN ('read', 'run', 'manage'));

-- Anyone, signed in or not, may read a public project's runs, logs and
-- files.
ALTER TABLE projects ADD COLUMN public boolean NOT NULL DEFAULT false;

-- A session is either the admin token's (admin set, as before) or a user's
-- (user_id set). A user's session doesn't end when the admin token changes.
-- The constraints are validated, and user_id indexed, in the next two
-- migrations (CONTRIBUTING.md, Migrations).
-- Only the server reads ui_sessions, and it handles both kinds:
-- squawk-ignore ban-drop-not-null
ALTER TABLE ui_sessions ALTER COLUMN admin DROP NOT NULL;
ALTER TABLE ui_sessions ADD COLUMN user_id uuid;
ALTER TABLE ui_sessions ADD CONSTRAINT ui_sessions_user_id_fkey
    FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE NOT VALID;
ALTER TABLE ui_sessions ADD CONSTRAINT ui_sessions_one_owner
    CHECK ((admin IS NULL) <> (user_id IS NULL)) NOT VALID;

-- A login code a user made (a server admin signed in as themselves) signs
-- the browser in as that user, not as the admin token, so the session ends
-- with the user's own access. `admin` still records the token, so changing
-- it ends codes as before.
ALTER TABLE ui_login_codes ADD COLUMN user_id uuid;
ALTER TABLE ui_login_codes ADD CONSTRAINT ui_login_codes_user_id_fkey
    FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE NOT VALID;

-- Who changed what in an org, newest first (auth.md, section 2). It names
-- its target rather than referencing it, so it outlives what it names.
CREATE TABLE audit_events (
    org_id         uuid NOT NULL REFERENCES orgs (id),
    id             uuid NOT NULL DEFAULT uuidv7(),
    at             timestamptz NOT NULL DEFAULT kiln_now(),
    -- 'admin_token': the admin token or a session it signed in; 'user'.
    actor_kind     text NOT NULL CHECK (actor_kind IN ('admin_token', 'user')),
    -- Not a reference: the row stays when the user is deleted.
    actor_user_id  uuid,
    -- The kiln_auth::Action, such as RunTrigger.
    action         text NOT NULL,
    -- What it was done to, such as `app/runs/12` or `members/<user id>`.
    target         text NOT NULL,
    details        jsonb NOT NULL DEFAULT '{}',
    PRIMARY KEY (org_id, id)
);
CREATE INDEX audit_events_by_time ON audit_events (org_id, at DESC);
