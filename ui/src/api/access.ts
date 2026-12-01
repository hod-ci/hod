// The caller's roles where a page is, from data the UI already loads: the
// session (org roles) and the org's project list (`my_role`). Signed out,
// both are empty: a public project is read-only.
import { useQuery } from '@tanstack/react-query'
import { type OrgRole, type ProjectRole, sessionOrgRole } from '~/lib/access'
import { isUnauthorized } from './client'
import { currentSessionQuery, projectsQuery } from './queries'

/** The signed-in session, or `undefined` while signed out or loading. */
export function useSession() {
  const q = useQuery(currentSessionQuery)
  // Only a 401 means signed out: a server error or a dropped connection
  // doesn't turn a signed-in page into a signed-out one.
  return { session: q.data, signedOut: isUnauthorized(q.error), loading: q.isPending }
}

/** The caller's role in `org`. */
export function useOrgRole(org: string): OrgRole | undefined {
  return sessionOrgRole(useSession().session, org)
}

/** The caller's role on each project of `org`, by name. */
export function useProjectRoles(org: string): Map<string, ProjectRole | undefined> {
  const projects = useQuery(projectsQuery(org)).data?.projects ?? []
  return new Map(projects.map((p) => [p.name, p.my_role ?? undefined]))
}

/** The caller's role on `project` of `org`. */
export function useProjectRole(org: string, project: string): ProjectRole | undefined {
  return useProjectRoles(org).get(project)
}
