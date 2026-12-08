import { expect, it } from 'vitest'
import type { Schemas } from '~/api/client'
import { notConnected, notConnectedText } from './connection'

const project = (p: Partial<Schemas['Project']>): Schemas['Project'] => ({
  name: 'infra',
  repo_url: 'https://github.com/hod-ci/infra.git',
  default_branch: 'main',
  public: false,
  connected: true,
  ...p,
})

it('says which repository the App lost, and why', () => {
  const p = project({
    connected: false,
    forge: { kind: 'github', repo: 'hod-ci/infra', repo_id: '7' },
    disconnected_reason: "removed from the GitHub App's repositories",
  })
  expect(notConnected(p)).toBe(true)
  expect(notConnectedText(p)).toBe(
    "The GitHub App can't see hod-ci/infra (removed from the GitHub App's repositories).",
  )
})

it('names the repository by its URL without a forge, and without a reason', () => {
  const p = project({ connected: false })
  expect(notConnectedText(p)).toBe("The GitHub App can't see github.com/hod-ci/infra.")
})

it('takes a project from an older server as connected', () => {
  const { connected: _, ...old } = project({})
  expect(notConnected(old as Schemas['Project'])).toBe(false)
})
