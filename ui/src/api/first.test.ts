import { QueryClient } from '@tanstack/react-query'
import { expect, test } from 'vitest'
import { seedFirstScreen } from './first'
import { jobQuery, runQuery } from './queries'

test('the page’s data seeds the run and job queries once', () => {
  const doc = document.implementation.createHTMLDocument()
  const el = doc.createElement('script')
  el.type = 'application/json'
  el.id = 'kiln-first'
  el.textContent = JSON.stringify({
    org: 'acme',
    project: 'app',
    number: 3,
    run: { id: 'r', number: 3, jobs: [] },
    job: { id: 'j', name: 'test (linux)' },
  })
  doc.head.append(el)
  const qc = new QueryClient()
  seedFirstScreen(qc, doc)
  expect(qc.getQueryData(runQuery('acme', 'app', 3).queryKey)).toMatchObject({ id: 'r' })
  expect(qc.getQueryData(jobQuery('acme', 'app', 3, 'test (linux)').queryKey)).toMatchObject({
    id: 'j',
  })
  expect(doc.getElementById('kiln-first')).toBeNull()
})
