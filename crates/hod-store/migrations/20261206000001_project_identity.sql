-- One project per repository (ADR-0023). Projects were found by their exact
-- repository URL, so a run triggered with https://github.com/acme/app and a
-- webhook's https://github.com/acme/app.git made two projects; and a name
-- doesn't stay with a repository: a rename split a project, and a new
-- repository under an old name would have taken the old one's secrets.
--
-- A repository on a configured forge is now its forge and the forge's ID for
-- it (forge, forge_repo_id), with its name now (forge_repo, refreshed from
-- each event). Any other repository is its URL key, hod_api::repo_key: the
-- host lowercased, without user or port, and the path without `.git` and
-- outer slashes, lowercased except in file:// URLs (github.com/acme/app).
-- Forge projects keep a key too, for finding them by URL; the server takes it
-- from any project that held it before, so a name finds one repository.
--
-- The forge IDs can't be had here: projects from before start without one,
-- and the first event or lookup from their forge whose URL has their key
-- gives them theirs (adoption). repo_url stays the URL the server clones
-- from; for forge projects, the forge's own, refreshed with the name.
SET LOCAL lock_timeout = '5s';

-- repo_key, in SQL, for the rows from before; the store computes it in
-- Rust from then on. A test checks the two agree.
CREATE FUNCTION pg_temp.repo_key(url text) RETURNS text
LANGUAGE plpgsql IMMUTABLE AS $$
DECLARE
    u text := regexp_replace(url, '^\s+|\s+$', '', 'g');
    scheme text;
    rest text;
    authority text;
    path text;
    fold boolean;
    host text;
    head text;
    port text;
    i int;
BEGIN
    i := strpos(u, '://');
    IF i > 0 THEN
        scheme := left(u, i - 1);
        IF scheme !~ '^[A-Za-z0-9+]+$' THEN
            RETURN NULL;
        END IF;
        rest := substr(u, i + 3);
        IF strpos(rest, '/') > 0 THEN
            authority := left(rest, strpos(rest, '/') - 1);
            path := substr(rest, strpos(rest, '/') + 1);
        ELSE
            authority := rest;
            path := '';
        END IF;
        fold := translate(scheme, 'FILE', 'file') <> 'file';
    ELSE
        -- scp-like: [user@]host:path, with no slash before the colon.
        i := strpos(u, ':');
        IF i = 0 THEN
            RETURN NULL;
        END IF;
        authority := left(u, i - 1);
        path := substr(u, i + 1);
        IF authority = '' OR strpos(authority, '/') > 0 THEN
            RETURN NULL;
        END IF;
        fold := true;
    END IF;
    host := regexp_replace(authority, '^.*@', '');
    IF strpos(host, ':') > 0 THEN
        i := length(host) - strpos(reverse(host), ':') + 1;
        head := left(host, i - 1);
        port := substr(host, i + 1);
        -- In [::1]:8080 the port follows the bracket; in [::1] the last
        -- colon is inside it.
        IF (left(head, 1) <> '[' OR right(head, 1) = ']') AND port ~ '^[0-9]*$' THEN
            host := head;
        END IF;
    END IF;
    path := trim(BOTH '/' FROM path);
    IF right(path, 4) = '.git' THEN
        path := left(path, length(path) - 4);
    END IF;
    path := rtrim(path, '/');
    IF path = '' THEN
        RETURN NULL;
    END IF;
    IF fold THEN
        path := translate(path, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz');
    END IF;
    RETURN translate(host, 'ABCDEFGHIJKLMNOPQRSTUVWXYZ', 'abcdefghijklmnopqrstuvwxyz') || '/' || path;
END
$$;

ALTER TABLE projects ADD COLUMN repo_key text;
UPDATE projects SET repo_key = pg_temp.repo_key(repo_url);

-- Two projects of one repository can't both keep their runs under one key,
-- and which to keep is the operator's call: stop, and say which they are.
DO $$
DECLARE
    found text;
BEGIN
    SELECT string_agg(format('%s: %s (%s)', o.name, d.names, d.repo_key), '; ')
    INTO found
    FROM (
        SELECT org_id, repo_key, string_agg(name, ', ' ORDER BY created_at, name) AS names
        FROM projects
        WHERE repo_key IS NOT NULL
        GROUP BY org_id, repo_key
        HAVING count(*) > 1
    ) d
    JOIN orgs o ON o.id = d.org_id;
    IF found IS NOT NULL THEN
        RAISE EXCEPTION 'projects of the same repository: %. Delete all but one of each, then start the server again', found;
    END IF;
    SELECT string_agg(format('%s (%s)', name, repo_url), ', ')
    INTO found
    FROM projects
    WHERE repo_key IS NULL;
    IF found IS NOT NULL THEN
        RAISE EXCEPTION 'projects whose repository URL isn''t a URL: %', found;
    END IF;
END
$$;

-- projects has a row per repository: its scans are short. The server that
-- relied on repo_url being unique is the one this migration replaces.
ALTER TABLE projects
    ADD COLUMN forge text,
    ADD COLUMN forge_repo_id bigint,
    ADD COLUMN forge_repo text,
    -- squawk-ignore disallowed-unique-constraint
    ADD CONSTRAINT projects_org_id_repo_key_key UNIQUE (org_id, repo_key),
    -- squawk-ignore disallowed-unique-constraint
    ADD CONSTRAINT projects_org_id_forge_repo_id_key UNIQUE (org_id, forge, forge_repo_id),
    -- squawk-ignore constraint-missing-not-valid
    ADD CONSTRAINT projects_forge_whole
        CHECK ((forge IS NULL) = (forge_repo_id IS NULL) AND (forge IS NULL) = (forge_repo IS NULL)),
    -- Only a forge project may lose its key: to a repository that took its
    -- old name, until its own next event names it again.
    -- squawk-ignore constraint-missing-not-valid
    ADD CONSTRAINT projects_found_somehow CHECK (repo_key IS NOT NULL OR forge IS NOT NULL),
    -- squawk-ignore ban-drop-constraint
    DROP CONSTRAINT projects_org_id_repo_url_key;

-- squawk-ignore ban-drop-function
DROP FUNCTION pg_temp.repo_key(text);

-- A run reports to its project's forge repository, under the name it has
-- when the report is made. Only the server this migration replaces read
-- these columns.
ALTER TABLE runs
    -- squawk-ignore ban-drop-constraint
    DROP CONSTRAINT runs_forge_repo,
    -- squawk-ignore ban-drop-column
    DROP COLUMN forge,
    -- squawk-ignore ban-drop-column
    DROP COLUMN forge_repo;

-- A Hod job's pushes are matched to their webhook events by project, which
-- the event's repository ID finds whatever URL it names the repository by.
-- What the table held was a day's worth, for a check that only matters
-- within minutes of a push.
-- squawk-ignore ban-drop-table
DROP TABLE hod_pushes;
CREATE TABLE hod_pushes (
    org_id      uuid NOT NULL REFERENCES orgs (id),
    project_id  uuid NOT NULL,
    git_ref     text NOT NULL,
    sha         text NOT NULL,
    job_id      uuid NOT NULL,
    created_at  timestamptz NOT NULL DEFAULT hod_now(),
    PRIMARY KEY (org_id, project_id, git_ref, sha),
    FOREIGN KEY (org_id, project_id) REFERENCES projects (org_id, id) ON DELETE CASCADE
);
CREATE INDEX hod_pushes_age ON hod_pushes (created_at);
