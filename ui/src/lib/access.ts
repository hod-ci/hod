// What the caller may do, from the roles the API reports (`my_role` on orgs
// and projects, the session's memberships): pages a role can never use are
// hidden, actions it can't take are shown disabled with the role they need
// (design/auth.md, phase A4). The server still checks every request.
import type { Schemas } from '~/api/client'

export type OrgRole = Schemas['OrgRole']
export type ProjectRole = Schemas['ProjectRole']

const orgRank: Record<OrgRole, number> = { viewer: 0, member: 1, owner: 2 }
const projectRank: Record<ProjectRole, number> = { read: 0, run: 1, manage: 2 }

/** Whether `have` is at least `need` in an org. */
export function hasOrgRole(have: OrgRole | undefined, need: OrgRole): boolean {
  return have !== undefined && orgRank[have] >= orgRank[need]
}

/** Whether `have` is at least `need` on a project. */
export function hasProjectRole(have: ProjectRole | undefined, need: ProjectRole): boolean {
  return have !== undefined && projectRank[have] >= projectRank[need]
}

/** The caller's role in `org` from their session: owner for server admins. */
export function sessionOrgRole(
  session: Schemas['CurrentSession'] | undefined,
  org: string,
): OrgRole | undefined {
  if (!session) return undefined
  if (session.server_admin) return 'owner'
  return session.orgs.find((m) => m.org === org)?.role
}

/** Why a project action is disabled, and whom to ask. */
export function needsProjectRole(need: ProjectRole, project: string, org: string): string {
  return `Needs the ${need} role on ${project}. Ask an owner of ${org}.`
}

/** Why an org action is disabled, and whom to ask. */
export function needsOrgRole(need: OrgRole, org: string): string {
  return `Needs the ${need} role in ${org}. Ask an owner of ${org}.`
}
