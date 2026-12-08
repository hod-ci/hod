import { expect, it } from 'vitest'
import type { Schemas } from '~/api/client'
import { addCommand, eventsText, failedText, listed, secretText } from './addRepository'

const repo = (full_name: string, archived = false): Schemas['GitHubRepository'] => ({
  id: full_name,
  full_name,
  url: `https://github.com/${full_name}.git`,
  private: false,
  archived,
})

it('leaves archived repositories out', () => {
  const repos = [repo('hod-ci/hod'), repo('hod-ci/old', true), repo('hod-ci/website')]
  expect(listed(repos).map((r) => r.full_name)).toEqual(['hod-ci/hod', 'hod-ci/website'])
})

it("names a webhook's events as the forge does", () => {
  expect(eventsText(['push', 'pull_request'])).toBe('push, pull request')
  expect(eventsText(['push', 'tag_push', 'merge_request'])).toBe('push, tag push, merge request')
  expect(eventsText(['release_created'])).toBe('release created')
})

it("says which of the server's settings is the webhook's secret", () => {
  expect(secretText('forgejo')).toContain('HOD_FORGEJO_WEBHOOK_SECRET')
  expect(secretText('gitlab', ['signing_token'])).toBe(
    "HOD_GITLAB_SIGNING_TOKEN from the server's settings, as the signing token",
  )
  expect(secretText('gitlab', ['secret_token'])).toContain('HOD_GITLAB_WEBHOOK_SECRET')
  const both = secretText('gitlab', ['signing_token', 'secret_token'])
  expect(both).toContain('HOD_GITLAB_SIGNING_TOKEN')
  expect(both).toContain('HOD_GITLAB_WEBHOOK_SECRET')
})

it('shows the command with the forge in it', () => {
  expect(addCommand('https://gitlab.com')).toBe(
    'hod project add https://gitlab.com/<owner>/<repository>',
  )
})

it('names the installations that could not be listed', () => {
  expect(failedText([{ account: 'other', reason: '403 Forbidden' }])).toBe(
    "Couldn't list the repositories of the App's installation on other: 403 Forbidden. The list is without them.",
  )
  expect(
    failedText([
      { account: 'a', reason: 'x' },
      { account: 'b', reason: 'y' },
    ]),
  ).toBe(
    "Couldn't list the repositories of the App's installation on a, b. The list is without them.",
  )
})
