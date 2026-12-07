import { describe, expect, it } from 'vitest'
import type { Schemas } from '~/api/client'
import { auditActor, auditText } from './auditText'

const ev = (
  action: string,
  target: string,
  details: Record<string, unknown> = {},
): Schemas['AuditEvent'] => ({
  id: '1',
  at: '2026-12-02T10:00:00Z',
  actor: 'u1',
  actor_name: 'maya',
  action,
  target,
  details: details as Schemas['AuditEvent']['details'],
})

describe('audit events read as sentences', () => {
  const names = new Map([['u2', 'alex']])
  it('for members and invites', () => {
    expect(auditText(ev('OrgMembers', 'members/u2', { role: 'owner' }), names)).toBe(
      'gave alex the owner role',
    )
    expect(auditText(ev('OrgMembers', 'members/u9', { removed: true }), names)).toBe(
      'removed a user from the org',
    )
    expect(auditText(ev('OrgMembers', 'invites/i1', { role: 'viewer' }))).toBe(
      'made a viewer invite link',
    )
    expect(auditText(ev('ProjectMembers', 'app/members/u2', { role: 'manage' }), names)).toBe(
      'gave alex the manage role on app',
    )
    expect(auditText(ev('InviteAccept', 'invites/i1', { role: 'member' }))).toBe(
      'joined through an invite link as member',
    )
    expect(auditText(ev('InviteAccept', 'invites/i1', { role: 'viewer', kept: 'owner' }))).toBe(
      'used a viewer invite link and kept the owner role',
    )
  })

  it('for settings and runs', () => {
    expect(
      auditText(ev('OrgSettings', 'settings', { role_rule: 'claims.iss == "x"', seeded: true })),
    ).toBe('set the default role rule from GitHub')
    expect(auditText(ev('ProjectSettings', 'app', { public: true }))).toBe('made app public')
    expect(auditText(ev('OrgSettings', 'settings', { role_rule: null }))).toBe(
      'removed the role rule',
    )
    expect(auditText(ev('RunCancel', 'app/runs/12'))).toBe('cancelled app/runs/12')
    expect(auditText(ev('SomethingNew', 'x'))).toBe('SomethingNew on x')
  })

  it('name the actor', () => {
    expect(auditActor(ev('RunTrigger', 'x'))).toBe('maya')
    expect(auditActor({ ...ev('RunTrigger', 'x'), actor: 'admin', actor_name: null })).toBe(
      'The admin token',
    )
    expect(
      auditActor({ ...ev('OrgSettings', 'settings'), actor: 'server', actor_name: null }),
    ).toBe('Hod')
  })
})
