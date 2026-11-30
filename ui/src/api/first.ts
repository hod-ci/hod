// The first screen's data, put into the page by the server for a signed-in
// run page (docs/design/ui.md, section 3): seeded into the cache so the
// first render needs no request.
import type { QueryClient } from '@tanstack/react-query'
import type { Schemas } from './client'
import { jobQuery, runQuery } from './queries'

interface First {
  org: string
  project: string
  number: number
  run: Schemas['Run']
  job?: Schemas['Job'] | null
}

/** Reads `#kiln-first` once, if the page has it, into `qc`. */
export function seedFirstScreen(qc: QueryClient, doc: Document = document) {
  const el = doc.getElementById('kiln-first')
  if (!el?.textContent) return
  el.remove()
  let first: First
  try {
    first = JSON.parse(el.textContent) as First
  } catch {
    return
  }
  if (!first.run || typeof first.number !== 'number') return
  const { org, project, number } = first
  qc.setQueryData(runQuery(org, project, number).queryKey, first.run)
  if (first.job) qc.setQueryData(jobQuery(org, project, number, first.job.name).queryKey, first.job)
}
