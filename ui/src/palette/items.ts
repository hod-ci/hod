// What ⌘K lists (design/ui.md, section 5): the server's search results
// (runs, failed jobs, projects) and actions matched in the browser. A
// query starting with `>` lists actions only.
import type { Schemas } from '~/api/client'
import type { Look } from '~/components/StatusBadge'
import { jobLook, runLook } from '~/components/StatusBadge'
import { ago } from '~/lib/time'

export type Section = 'Recent' | 'Runs' | 'Jobs' | 'Projects' | 'Actions'

export interface Item {
  /** Unique in the list. */
  id: string
  section: Section
  label: string
  detail?: string
  look?: Look
  /** A path inside the UI to open; actions have `act` instead. */
  href?: string
  act?: () => unknown
  /** The action's own key, shown beside it. */
  kbd?: string
}

/** An action, before matching. */
export interface Action {
  id: string
  label: string
  detail?: string
  kbd?: string
  act: () => unknown
}

/** What the query asks for: actions only after `>`, and the text. */
export function parseQuery(raw: string): { actionsOnly: boolean; text: string } {
  const t = raw.trimStart()
  return t.startsWith('>')
    ? { actionsOnly: true, text: t.slice(1).trim() }
    : { actionsOnly: false, text: raw.trim() }
}

/**
 * How well `text` matches `label`: higher is better, 0 is no match. Words
 * may come in any order; each must start a word of the label or appear in
 * it.
 */
export function score(label: string, text: string): number {
  const l = label.toLowerCase()
  const words = text.toLowerCase().split(/\s+/).filter(Boolean)
  if (words.length === 0) return 1
  let total = 0
  for (const w of words) {
    const i = l.indexOf(w)
    if (i < 0) return 0
    total += i === 0 ? 3 : /\W/.test(l[i - 1] ?? '') ? 2 : 1
  }
  return total
}

/** Actions that match `text`, best first. */
export function matchActions(actions: readonly Action[], text: string): Item[] {
  return actions
    .map((a) => ({ a, s: score(a.label, text) }))
    .filter((x) => x.s > 0)
    .sort((x, y) => y.s - x.s)
    .map(({ a }) => ({
      id: `action:${a.id}`,
      section: 'Actions' as const,
      label: a.label,
      ...(a.detail ? { detail: a.detail } : {}),
      ...(a.kbd ? { kbd: a.kbd } : {}),
      act: a.act,
    }))
}

/** The server's results as items: runs, then failed jobs, then projects. */
export function resultItems(org: string, r: Schemas['SearchResults'], now = Date.now()): Item[] {
  const runs: Item[] = r.runs.map((run) => {
    const look = runLook(run.status, run.result)
    const when =
      run.status === 'ended'
        ? ago(run.finished_at ?? run.created_at, now)
        : look.label.toLowerCase()
    return {
      id: `run:${run.project}#${run.number}`,
      section: 'Runs',
      label: `#${run.number}  ${run.title || run.project}`,
      detail: `${look.label.toLowerCase()} · ${run.project} · ${when}`,
      look,
      href: `/${org}/${run.project}/runs/${run.number}`,
    }
  })
  const jobs: Item[] = r.jobs.map((j) => ({
    id: `job:${j.project}#${j.number}/${j.name}`,
    section: 'Jobs',
    label: j.name,
    detail: `in #${j.number} ${j.run_title}${j.reason ? ` · ${j.reason}` : ''}`,
    look: jobLook('ended', j.result ?? null),
    href: `/${org}/${j.project}/runs/${j.number}/jobs/${encodeURIComponent(j.name)}`,
  }))
  const projects: Item[] = r.projects.map((p) => ({
    id: `project:${p.name}`,
    section: 'Projects',
    label: p.name,
    detail: p.repo_url.replace(/^\w+:\/\//, ''),
    href: `/${org}/${p.name}`,
  }))
  return [...runs, ...jobs, ...projects]
}

/** A recently opened item, kept in the browser. */
export interface Recent {
  id: string
  label: string
  detail?: string
  href: string
}

const RECENT_KEY = 'kiln.palette.recent'
const MAX_RECENT = 8

export function loadRecent(org: string): Recent[] {
  try {
    const all = JSON.parse(localStorage.getItem(RECENT_KEY) ?? '{}') as Record<string, Recent[]>
    return Array.isArray(all[org]) ? all[org] : []
  } catch {
    return []
  }
}

export function remember(org: string, item: Item) {
  if (!item.href) return
  try {
    const all = JSON.parse(localStorage.getItem(RECENT_KEY) ?? '{}') as Record<string, Recent[]>
    // A recent item's own ID, not its `recent:` one, so picking it again
    // moves it up instead of adding it twice.
    const id = item.id.replace(/^recent:/, '')
    const entry: Recent = {
      id,
      label: item.label,
      href: item.href,
      ...(item.detail ? { detail: item.detail } : {}),
    }
    all[org] = [entry, ...(all[org] ?? []).filter((r) => r.id !== id)].slice(0, MAX_RECENT)
    localStorage.setItem(RECENT_KEY, JSON.stringify(all))
  } catch {}
}

export const recentItems = (recent: readonly Recent[]): Item[] =>
  recent.map((r) => ({ ...r, id: `recent:${r.id}`, section: 'Recent' as const }))
