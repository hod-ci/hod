import { describe, expect, it } from 'vitest'
import {
  hasOrgRole,
  hasProjectRole,
  needsOrgRole,
  needsProjectRole,
  sessionOrgRole,
} from './access'

describe('roles', () => {
  it('order org roles, and nothing has no role', () => {
    expect(hasOrgRole('owner', 'member')).toBe(true)
    expect(hasOrgRole('member', 'member')).toBe(true)
    expect(hasOrgRole('viewer', 'member')).toBe(false)
    expect(hasOrgRole(undefined, 'viewer')).toBe(false)
  })

  it('order project roles', () => {
    expect(hasProjectRole('manage', 'run')).toBe(true)
    expect(hasProjectRole('read', 'run')).toBe(false)
    expect(hasProjectRole(undefined, 'read')).toBe(false)
  })

  it('read the org role from the session, owners for server admins', () => {
    const s = { server_admin: false, orgs: [{ org: 'acme', role: 'viewer' as const }] }
    expect(sessionOrgRole(s, 'acme')).toBe('viewer')
    expect(sessionOrgRole(s, 'other')).toBeUndefined()
    expect(sessionOrgRole({ ...s, server_admin: true }, 'other')).toBe('owner')
    expect(sessionOrgRole(undefined, 'acme')).toBeUndefined()
  })

  it('say what is needed and whom to ask', () => {
    expect(needsProjectRole('run', 'app', 'acme')).toBe(
      'Needs the run role on app. Ask an owner of acme.',
    )
    expect(needsOrgRole('owner', 'acme')).toBe(
      'Needs the owner role in acme. Ask an owner of acme.',
    )
  })
})
