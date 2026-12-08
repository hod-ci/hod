import { expect, it } from 'vitest'
import type { Schemas } from '~/api/client'
import { pullRequestsWait, secretCommand, starterPipeline, starterSecret } from './checklist'

const runner = (r: Partial<Schemas['RunnerSummary']>): Schemas['RunnerSummary'] => ({
  id: '1',
  name: 'r1',
  pool: 'default',
  labels: [],
  capabilities: [],
  slots: 1,
  ephemeral: false,
  created_at: '2026-12-09T10:00:00Z',
  last_seen_at: '2026-12-09T10:00:00Z',
  status: 'online',
  trust: 'unprotected',
  version: '0.0.0',
  ...r,
})

it('warns only when no online runner takes unprotected jobs', () => {
  expect(pullRequestsWait([runner({})])).toBe(false)
  expect(pullRequestsWait([])).toBe(true)
  expect(pullRequestsWait([runner({ trust: 'protected' })])).toBe(true)
  for (const status of ['offline', 'draining', 'gone'])
    expect(pullRequestsWait([runner({ status })])).toBe(true)
  expect(pullRequestsWait([runner({ trust: 'protected' }), runner({ id: '2' })])).toBe(false)
})

it("doesn't know while the runners can't be listed", () => {
  expect(pullRequestsWait(undefined)).toBeUndefined()
})

it("stores the starter's secret for the project", () => {
  expect(secretCommand('website')).toBe('hod secret set DEPLOY_TOKEN --project website')
  expect(starterPipeline).toContain(`secrets: [${starterSecret}]`)
  expect(starterPipeline).toMatch(/^version: 0$/m)
})
