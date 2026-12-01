// The audit log's filters (design/auth.md, phase A4). Like the run lists'
// (runFilters.ts), they live in the URL and filter on the server.
import { ACTION_GROUPS } from './auditText'

export interface AuditFilters {
  /** A user's ID, or `admin` for the admin token. */
  actor?: string | undefined
  /** One of [`ACTION_GROUPS`], by label. */
  group?: string | undefined
  /** Targets starting with this, such as `app/`. */
  target?: string | undefined
  /** From this day (`YYYY-MM-DD`), in the browser's time zone. */
  from?: string | undefined
  /** Up to and including this day. */
  to?: string | undefined
}

const str = (v: unknown) => (typeof v === 'string' && v.trim() !== '' ? v.trim() : undefined)
const day = (v: unknown) => {
  const s = str(v)
  return s && /^\d{4}-\d{2}-\d{2}$/.test(s) ? s : undefined
}

/** Filters from search params, dropping what isn't one. */
export function parseAuditFilters(search: Record<string, unknown>): AuditFilters {
  const f: AuditFilters = {}
  const actor = str(search.actor)
  if (actor) f.actor = actor
  const group = str(search.group)
  if (group && ACTION_GROUPS.some((g) => g.label === group)) f.group = group
  const target = str(search.target)
  if (target) f.target = target
  const from = day(search.from)
  if (from) f.from = from
  const to = day(search.to)
  if (to) f.to = to
  return f
}

/** Midnight at the start of `d`, local time, as RFC 3339. */
function startOf(d: string, plusDays = 0): string {
  const [y, m, dd] = d.split('-').map(Number)
  return new Date(y ?? 1970, (m ?? 1) - 1, (dd ?? 1) + plusDays).toISOString()
}

/** The audit endpoint's query parameters for `f`. */
export function auditQuery(f: AuditFilters) {
  const actions = ACTION_GROUPS.find((g) => g.label === f.group)?.actions
  return {
    ...(f.actor ? { actor: f.actor } : {}),
    ...(actions ? { action: actions.join(',') } : {}),
    ...(f.target ? { target: f.target } : {}),
    ...(f.from ? { after: startOf(f.from) } : {}),
    ...(f.to ? { before: startOf(f.to, 1) } : {}),
  }
}
