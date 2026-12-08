// What "Add repository" shows (design/connect-repository.md, section 5),
// apart from React: which repositories the GitHub list offers, and the
// webhook a GitLab or Forgejo repository needs.
import type { Schemas } from '~/api/client'

type Repository = Schemas['GitHubRepository']

/** The repositories to list: archived ones never get pushes, so they're left out. */
export const listed = (repos: readonly Repository[]): Repository[] =>
  repos.filter((r) => !r.archived)

/** The one-line note for installations whose repositories couldn't be listed. */
export function failedText(failed: readonly Schemas['FailedInstallation'][]): string {
  const accounts = failed.map((f) => f.account).join(', ')
  const reasons = failed.length === 1 ? `: ${failed[0]?.reason}` : ''
  return `Couldn't list the repositories of the App's installation on ${accounts}${reasons}. The list is without them.`
}

const eventNames: Record<string, string> = {
  push: 'push',
  pull_request: 'pull request',
  tag_push: 'tag push',
  merge_request: 'merge request',
}

/** A webhook's events as the forge's settings name them: "push, pull request". */
export const eventsText = (events: readonly string[]): string =>
  events.map((e) => eventNames[e] ?? e.replaceAll('_', ' ')).join(', ')

/** Where the webhook's secret comes from, in the server's settings. */
export function secretText(forge: 'gitlab' | 'forgejo', auth: readonly string[] = []): string {
  if (forge === 'forgejo') return "HOD_FORGEJO_WEBHOOK_SECRET from the server's settings"
  const signing = auth.includes('signing_token')
  const token = auth.includes('secret_token')
  if (signing && token)
    return "HOD_GITLAB_SIGNING_TOKEN as the signing token, or HOD_GITLAB_WEBHOOK_SECRET as the secret token, from the server's settings"
  if (token) return "HOD_GITLAB_WEBHOOK_SECRET from the server's settings, as the secret token"
  return "HOD_GITLAB_SIGNING_TOKEN from the server's settings, as the signing token"
}

/** The CLI command that adds a repository as a project before its first push. */
export const addCommand = (url: string): string => `hod project add ${url}/<owner>/<repository>`
