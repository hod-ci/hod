import { expect, test } from 'vitest'
import { matchActions, parseQuery, resultItems, score } from './items'

test('a leading > asks for actions only', () => {
  expect(parseQuery('> rerun ')).toEqual({ actionsOnly: true, text: 'rerun' })
  expect(parseQuery('git proxy ')).toEqual({ actionsOnly: false, text: 'git proxy' })
})

test('actions match word starts best, in any order', () => {
  expect(score('Rerun failed jobs of #1427', 'rerun')).toBeGreaterThan(
    score('Rerun failed jobs of #1427', 'erun'),
  )
  expect(score('Switch to the light theme', 'theme light')).toBeGreaterThan(0)
  expect(score('Sign out', 'rerun')).toBe(0)
  const act = () => {}
  const items = matchActions(
    [
      { id: 'out', label: 'Sign out', act },
      { id: 'theme', label: 'Use the dark theme', act },
      { id: 'run', label: 'Run pipeline on main', act, kbd: 'N' },
    ],
    'run',
  )
  expect(items.map((i) => i.id)).toEqual(['action:run'])
  expect(items[0]?.kbd).toBe('N')
  expect(matchActions([{ id: 'x', label: 'X', act }], '')).toHaveLength(1)
})

test('search results become runs, failed jobs, then projects', () => {
  const items = resultItems(
    'acme',
    {
      projects: [
        { name: 'app', repo_url: 'https://g.test/acme/app', default_branch: 'main', public: false },
      ],
      runs: [
        {
          id: 'r',
          org: 'acme',
          project: 'app',
          number: 7,
          repo_url: '',
          status: 'ended',
          result: 'failure',
          attempt: 1,
          trigger: 'push',
          sha: '',
          ref: '',
          title: 'Cache the git proxy',
          created_at: '2026-11-30T10:00:00Z',
          finished_at: '2026-11-30T10:00:00Z',
        },
      ],
      jobs: [
        {
          project: 'app',
          number: 7,
          run_title: 'Cache the git proxy',
          name: 'test (1)',
          result: 'failure',
          reason: 'step 2 failed',
        },
      ],
    },
    Date.parse('2026-11-30T11:00:00Z'),
  )
  expect(items.map((i) => [i.section, i.label, i.href])).toEqual([
    ['Runs', '#7  Cache the git proxy', '/acme/app/runs/7'],
    ['Jobs', 'test (1)', '/acme/app/runs/7/jobs/test%20(1)'],
    ['Projects', 'app', '/acme/app'],
  ])
  expect(items[0]?.detail).toBe('failed · app · 1h ago')
})
