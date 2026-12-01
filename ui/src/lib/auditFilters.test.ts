import { describe, expect, it } from 'vitest'
import { auditQuery, parseAuditFilters } from './auditFilters'

describe('audit filters', () => {
  it('keep only what is a filter', () => {
    expect(
      parseAuditFilters({ actor: 'admin', group: 'Runners', target: ' app/ ', from: 'nope', x: 1 }),
    ).toEqual({ actor: 'admin', group: 'Runners', target: 'app/' })
    expect(parseAuditFilters({ group: 'Not a group' })).toEqual({})
  })

  it('become the endpoint query, days covering whole days', () => {
    const q = auditQuery({ group: 'Settings', from: '2026-12-01', to: '2026-12-01' })
    expect(q.action).toBe('OrgSettings,ProjectSettings')
    expect(new Date(q.before ?? '').getTime() - new Date(q.after ?? '').getTime()).toBe(
      24 * 3600_000,
    )
    expect(auditQuery({})).toEqual({})
  })
})
