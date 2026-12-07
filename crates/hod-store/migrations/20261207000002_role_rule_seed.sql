-- The default role rule from GitHub (design/auth.md, section 5; KIL-259).
-- A server with GitHub sign-in writes a rule for the App's owner org into
-- an org that has never had one. role_rule_set_at says when the org's rule
-- was last set or removed by anyone: NULL means never, the only case the
-- server seeds, so a rule an owner removed stays removed. An org that has a
-- rule, or whose audit log shows one set or removed, has had one.
SET LOCAL lock_timeout = '5s';

ALTER TABLE orgs ADD COLUMN role_rule_set_at timestamptz;
UPDATE orgs SET role_rule_set_at = hod_now()
WHERE role_rule IS NOT NULL
   OR EXISTS (SELECT 1 FROM audit_events a
              WHERE a.org_id = orgs.id AND a.action = 'OrgSettings' AND a.details ? 'role_rule');

-- 'server': Hod itself, such as seeding that rule. The new check only
-- allows more than the old one; it's validated in ..._03.
-- squawk-ignore ban-drop-constraint
ALTER TABLE audit_events DROP CONSTRAINT audit_events_actor_kind_check;
ALTER TABLE audit_events ADD CONSTRAINT audit_events_actor_kind_check
    CHECK (actor_kind IN ('admin_token', 'user', 'server')) NOT VALID;
