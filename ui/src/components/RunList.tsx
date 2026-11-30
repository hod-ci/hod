// Runs as a dense list: state, project and number, ref, when. The full
// run lists (filters, keyboard, virtualised) come with UI phase 5.
import { Link } from '@tanstack/react-router'
import type { Schemas } from '~/api/client'
import { ago } from '~/lib/time'
import { runLook, StatusBadge } from './StatusBadge'

type Run = Schemas['Run']

export function RunList({ org, runs }: { org: string; runs: Run[] }) {
  return (
    <ul className="divide-y divide-subtle overflow-hidden rounded-xl border border-subtle bg-surface">
      {runs.map((r) => (
        <li key={r.id} className="flex h-11 items-center gap-3 px-3 text-[13px]">
          <StatusBadge look={runLook(r.status, r.result)} className="w-28 shrink-0" />
          <Link
            to="/$org/$project/runs/$number"
            params={{ org, project: r.project, number: r.number }}
            className="min-w-0 truncate font-medium hover:text-accent"
          >
            {r.project} <span className="font-mono text-secondary">#{r.number}</span>
          </Link>
          <span className="min-w-0 truncate font-mono text-[12px] text-secondary">
            {shortRef(r.ref)}
            {r.sha && <span className="ml-2 text-faint">{r.sha.slice(0, 7)}</span>}
          </span>
          <span className="ml-auto shrink-0 text-[12px] text-faint">
            {ago(r.finished_at ?? r.started_at ?? r.created_at)}
          </span>
        </li>
      ))}
    </ul>
  )
}

export const shortRef = (ref: string) => ref.replace(/^refs\/(heads|tags)\//, '')
