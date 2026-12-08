// What a Not connected project says (design/connect-repository.md,
// sections 6 and 7): its forge's App lost its repository, and the project
// keeps its runs, secrets and schedules.
import type { Schemas } from '~/api/client'

type Project = Schemas['Project']

/** Whether the project's forge App can't see its repository. */
export const notConnected = (p: Project): boolean => p.connected === false

/** "The GitHub App can't see hod-ci/infra (removed from the GitHub App's repositories)." */
export function notConnectedText(p: Project): string {
  const repo = p.forge?.repo ?? p.repo_url.replace(/^\w+:\/\//, '').replace(/\.git$/, '')
  const app = p.forge?.kind === 'github' || !p.forge ? 'The GitHub App' : "The forge's App"
  const why = p.disconnected_reason ? ` (${p.disconnected_reason})` : ''
  return `${app} can't see ${repo}${why}.`
}
