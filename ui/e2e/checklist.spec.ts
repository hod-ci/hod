// A project with no runs (design/connect-repository.md, section 8):
// ui_e2e adds acme/blog as project blog without running it. Its page
// shows the checklist, with no runner warning since an unprotected runner
// is online, and turns into the run list when a run starts.
import { readFileSync } from 'node:fs'
import { expect, type Page, test } from '@playwright/test'
import { infoFile } from '../playwright.config'

const info = (): { token: string } => JSON.parse(readFileSync(infoFile, 'utf8'))

async function signIn(page: Page) {
  const r = await page.request.post('/api/v1/sessions/codes', {
    headers: { authorization: `Bearer ${info().token}` },
  })
  await page.goto(`/login?code=${(await r.json()).code}`)
  await expect(page).toHaveURL(/\/acme$/)
}

test('a project with no runs shows what is left to do until its first run', async ({ page }) => {
  await signIn(page)
  await page.goto('/acme/blog')
  const checklist = page.getByRole('region', { name: 'Set up blog' })
  await expect(checklist.getByText('Add .hod/pipeline.yaml')).toBeVisible()
  await expect(checklist.getByText('hod secret set DEPLOY_TOKEN --project blog')).toBeVisible()
  await expect(checklist.getByRole('link', { name: /A first pipeline/ })).toHaveAttribute(
    'href',
    'https://docs.hod.sh/start/first-pipeline',
  )
  await expect(checklist.getByText('Waiting for the first run…')).toBeVisible()
  // ui_e2e's unprotected runner is online.
  await expect(checklist.getByText(/Pull requests will wait/)).toHaveCount(0)

  const projects = await page.request.get('/api/v1/orgs/acme/projects')
  const blog = (await projects.json()).projects.find((p: { name: string }) => p.name === 'blog')
  const r = await page.request.post('/api/v1/orgs/acme/runs', {
    headers: { authorization: `Bearer ${info().token}` },
    data: { repo_url: blog.repo_url },
  })
  expect(r.ok()).toBe(true)
  // The event stream brings the run; the list takes the checklist's place.
  await expect(page.locator('[data-list-row]')).toHaveCount(1)
  await expect(checklist).toHaveCount(0)
})
