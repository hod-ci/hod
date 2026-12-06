// Actions lists and ⌘K share: rerun a run's failed jobs, and run a
// project's pipeline on a branch. The server's events then update every
// list; the run page follows its own.
import { api, call } from './client'

/** Reruns `number`'s failed jobs (or all of them). */
export function rerun(
  org: string,
  project: string,
  number: number,
  jobs: 'failed' | 'all' = 'failed',
) {
  return call(
    api.POST('/api/v1/orgs/{org}/projects/{project}/runs/{number}/rerun', {
      params: { path: { org, project, number } },
      body: { jobs },
    }),
  )
}

/** Starts a run of project `project` at the head of `branch`; the server
 * reads it from the project's repository, wherever it is now. */
export function runPipeline(org: string, project: string, branch: string) {
  return call(
    api.POST('/api/v1/orgs/{org}/runs', {
      params: { path: { org } },
      body: { project, ref: branch },
    }),
  )
}
