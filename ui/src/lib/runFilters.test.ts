import { expect, test } from 'vitest'
import { filtersToQuery, parseFilters, pullNumber, triggerText } from './runFilters'

test('filters come from the URL, dropping what is not one', () => {
  expect(
    parseFilters({
      q: '  webhook ',
      status: 'failed,bogus,failed',
      branch: 'main',
      not: 'renovate/*',
      trigger: 'push',
      mine: true,
      colour: 'red',
    }),
  ).toEqual({
    q: 'webhook',
    status: ['failed'],
    branch: 'main',
    not: 'renovate/*',
    trigger: 'push',
    mine: true,
  })
  expect(parseFilters({ trigger: 'webhook', mine: 'no', q: '  ' })).toEqual({})
  expect(parseFilters({ status: ['running', 'waiting'] }).status).toEqual(['running', 'waiting'])
})

test('filters go to the server as its query parameters', () => {
  expect(
    filtersToQuery({ q: '#2', status: ['failed', 'cancelled'], branch: 'main', not: 'dep/*' }),
  ).toEqual({ q: '#2', status: 'failed,cancelled', ref: 'main', branch_not: 'dep/*' })
  expect(filtersToQuery({})).toEqual({})
})

test('what started a run, in words', () => {
  expect(triggerText({ trigger: 'push', actor: 'maya', ref: 'refs/heads/main' })).toBe(
    'push by maya',
  )
  expect(triggerText({ trigger: 'pull_request', actor: 'x', ref: 'refs/pull/418/head' })).toBe(
    'pull request #418',
  )
  expect(triggerText({ trigger: 'manual', actor: '', ref: '' })).toBe('manual')
  expect(pullNumber('refs/merge-requests/7/head')).toBe(7)
  expect(pullNumber('refs/heads/main')).toBeNull()
})
