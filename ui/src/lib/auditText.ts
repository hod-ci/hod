// An audit event as one sentence ("maya gave alex the owner role"), and
// the groups the audit log's action filter offers (design/auth.md, phase
// A4). Events name their target as a path, such as `members/<user id>`,
// `app/runs/12` or `invites/<id>`; `names` turns user IDs into names.
import type { Schemas } from '~/api/client'

type Event = Schemas['AuditEvent']

/** The action filter's groups, in the order the menu shows them. */
export const ACTION_GROUPS: { label: string; actions: string[] }[] = [
  { label: 'Members and invites', actions: ['OrgMembers', 'ProjectMembers', 'InviteAccept'] },
  { label: 'Settings', actions: ['OrgSettings', 'ProjectSettings'] },
  { label: 'Secrets', actions: ['OrgSecrets', 'ProjectSecretWrite'] },
  { label: 'Runners', actions: ['Runners'] },
  { label: 'Tokens', actions: ['TokenCreate', 'OwnTokens', 'OrgTokens'] },
  { label: 'Schedules', actions: ['ScheduleWrite'] },
  { label: 'Runs', actions: ['RunTrigger', 'RunCancel', 'RunRerun'] },
]

const str = (v: unknown): string | undefined => (typeof v === 'string' ? v : undefined)

/** The user a `members/<id>` (or `<project>/members/<id>`) target names. */
function member(target: string, names: Map<string, string>): string {
  const id = target.split('/').at(-1) ?? ''
  return names.get(id) ?? 'a user'
}

/** What `e` did, as a sentence without its actor. */
export function auditText(e: Event, names: Map<string, string> = new Map()): string {
  const d = (e.details ?? {}) as Record<string, unknown>
  const t = e.target
  switch (e.action) {
    case 'OrgMembers':
      if (t.startsWith('invites/'))
        return d.revoked ? 'revoked an invite link' : `made a ${str(d.role) ?? ''} invite link`
      if (d.removed) return `removed ${member(t, names)} from the org`
      return `gave ${member(t, names)} the ${str(d.role) ?? ''} role`
    case 'ProjectMembers': {
      const project = t.split('/')[0]
      if (d.removed) return `took ${member(t, names)}'s own role on ${project} away`
      return `gave ${member(t, names)} the ${str(d.role) ?? ''} role on ${project}`
    }
    case 'InviteAccept':
      return str(d.kept)
        ? `used a ${str(d.role) ?? ''} invite link and kept the ${str(d.kept)} role`
        : `joined through an invite link as ${str(d.role) ?? 'a member'}`
    case 'OrgSettings':
      if ('default_project_role' in d)
        return `set the default project role to ${str(d.default_project_role)}`
      if ('token_max_days' in d) return `set the longest token lifetime to ${d.token_max_days} days`
      if ('role_rule' in d) {
        if (d.seeded) return 'set the default role rule from GitHub'
        return d.role_rule ? 'changed the role rule' : 'removed the role rule'
      }
      return 'changed the org settings'
    case 'ProjectSettings':
      if ('public' in d) return d.public ? `made ${t} public` : `made ${t} private`
      return `changed ${t}'s settings`
    case 'RunTrigger':
      return `started ${t}`
    case 'RunCancel':
      return `cancelled ${t}`
    case 'RunRerun':
      return `reran ${t}`
    case 'OrgSecrets':
      return `changed the org secret ${t}`
    case 'ProjectSecretWrite':
      return `changed the secret ${t}`
    case 'Runners':
      return `changed runners (${t})`
    case 'ScheduleWrite':
      return `changed the schedule ${t}`
    case 'TokenCreate':
      return 'made a personal token'
    case 'OwnTokens':
    case 'OrgTokens':
      return 'revoked a personal token'
    default:
      return `${e.action} on ${t}`
  }
}

/** Who did `e`: a name, the admin token, Hod itself, or a user since deleted. */
export function auditActor(e: Event): string {
  if (e.actor === 'admin') return 'The admin token'
  if (e.actor === 'server') return 'Hod'
  return e.actor_name ?? 'A deleted user'
}
