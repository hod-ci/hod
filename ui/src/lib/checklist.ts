// What a project with no runs shows (design/connect-repository.md, section
// 8), apart from React: the starter pipeline, the command that stores its
// secret, and whether pull requests would wait for a runner.
import type { Schemas } from '~/api/client'
import starter from './starter-pipeline.yaml?raw'

/**
 * A pipeline to start from: `check` on every push and pull request, and
 * `deploy`, which gets one secret, only for pushes to the default branch.
 * hod-pipeline's tests compile it.
 */
export const starterPipeline: string = starter

/** The secret the starter's `deploy` job is granted. */
export const starterSecret = 'DEPLOY_TOKEN'

/** The command that stores the starter's secret for `project`. */
export const secretCommand = (project: string): string =>
  `hod secret set ${starterSecret} --project ${project}`

/**
 * Whether pull requests would wait: no online runner takes unprotected
 * jobs (KIL-198). Offline, draining and gone runners take none (KIL-264).
 * Unknown (`undefined`) while the runners can't be listed.
 */
export function pullRequestsWait(
  runners: readonly Schemas['RunnerSummary'][] | undefined,
): boolean | undefined {
  if (!runners) return undefined
  return !runners.some((r) => r.trust === 'unprotected' && r.status === 'online')
}
