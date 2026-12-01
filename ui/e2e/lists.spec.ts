// Run lists end to end (design/ui.md, section 5): a project's page with
// its history, filters that live in the URL, the list keys, a run that
// appears by itself, a rerun from the keyboard, and what kind of page
// each one is. ui_e2e seeds `web` (three runs on trunk, one on
// renovate/tokio, one on itay/log-sse) and `api` (its newest run on trunk
// fails).
import { readFileSync } from 'node:fs'
import { expect, type Page, test } from '@playwright/test'
import { infoFile } from '../playwright.config'

interface Info {
  url: string
  token: string
}
const info = (): Info => JSON.parse(readFileSync(infoFile, 'utf8'))
const admin = (i: Info) => ({ authorization: `Bearer ${i.token}` })

async function signIn(page: Page) {
  const i = info()
  const r = await page.request.post('/api/v1/sessions/codes', { headers: admin(i) })
  const { code } = await r.json()
  await page.goto(`/login?code=${code}`)
  await expect(page).toHaveURL(/\/acme$/)
}

const rows = (page: Page) => page.locator('main li a[href*="/runs/"]')

test('a project page filters its runs, and the filters live in the URL', async ({ page }) => {
  await signIn(page)
  await page.goto('/acme/web')
  await expect(page.getByRole('heading', { name: 'web', exact: true })).toBeVisible()
  await expect(page.getByRole('region', { name: /^trunk, last \d+ runs$/ })).toBeVisible()
  await expect(rows(page)).toHaveCount(5)

  // Text, after a pause in typing; `/` focuses the box.
  await page.keyboard.press('/')
  await page.keyboard.type('lazy')
  await expect(page).toHaveURL(/q=lazy/)
  await expect(rows(page)).toHaveCount(3)

  // Leave out renovate's branches.
  await page.getByRole('button', { name: 'Branch' }).click()
  await page.getByRole('menuitem', { name: /Any but renovate\/\*/ }).click()
  await expect(page).toHaveURL(/not=renovate/)
  await expect(rows(page)).toHaveCount(2)
  await expect(page.getByText('renovate/tokio')).toHaveCount(0)

  // The URL holds them: a reload shows the same list.
  await page.reload()
  await expect(rows(page)).toHaveCount(2)
  await expect(page.getByRole('textbox', { name: 'Filter runs' })).toHaveValue('lazy')

  // Status: none of web's runs failed.
  await page.getByRole('button', { name: 'Status' }).click()
  await page.getByRole('menuitemcheckbox', { name: 'Failed' }).click()
  await page.keyboard.press('Escape')
  await expect(page.getByText('No runs match')).toBeVisible()
  await page.getByRole('button', { name: 'Clear the filters' }).click()
  await expect(page).toHaveURL(/\/acme\/web$/)
  await expect(rows(page)).toHaveCount(5)
})

test('keys move and open, and a new run appears by itself', async ({ page }) => {
  await signIn(page)
  await page.goto('/acme/web')
  await expect(rows(page)).toHaveCount(5)
  const i = info()
  const r = await page.request.post('/api/v1/orgs/acme/runs', {
    headers: admin(i),
    data: { repo_url: await repoOf(page, 'web'), ref: 'itay/log-sse' },
  })
  expect(r.status(), await r.text()).toBe(201)
  const run = await r.json()
  await expect(rows(page)).toHaveCount(6)
  await expect(rows(page).first()).toContainText(`#${run.number}`)

  await page.keyboard.press('j')
  await page.keyboard.press('j')
  await expect(page.locator('[data-selected]')).toHaveCount(1)
  await page.keyboard.press('Enter')
  await expect(page).toHaveURL(new RegExp(`/acme/web/runs/${run.number - 1}`))
})

test('the org home shows projects with their history and the latest runs', async ({ page }) => {
  await signIn(page)
  const card = page
    .getByRole('listitem')
    .filter({ has: page.getByRole('link', { name: 'api', exact: true }) })
  await expect(card.getByText('Failing')).toBeVisible()
  await expect(card.getByRole('link', { name: /^#\d+ · Failed/ })).toBeVisible()
  await page.getByRole('link', { name: 'All runs →' }).click()
  await expect(page).toHaveURL(/\/acme\/runs$/)
  await page.getByRole('button', { name: 'Project', exact: true }).click()
  await page.getByRole('menuitemradio', { name: 'api' }).click()
  await expect(page).toHaveURL(/project=api/)
  await expect(rows(page).first()).toContainText('api')
})

test('each page says what it is, and org tabs mark the current one', async ({ page }) => {
  await signIn(page)
  const tabs = page.getByRole('navigation', { name: 'Sections' })
  await expect(page.getByRole('heading', { name: 'acme', exact: true })).toBeVisible()
  await expect(page.getByText('Organization', { exact: true })).toBeVisible()
  await expect(tabs.getByRole('link', { name: 'Overview' })).toHaveAttribute('aria-current', 'page')
  await tabs.getByRole('link', { name: 'Runs' }).click()
  await expect(page).toHaveURL(/\/acme\/runs$/)
  await expect(tabs.getByRole('link', { name: 'Runs' })).toHaveAttribute('aria-current', 'page')
  await expect(tabs.getByRole('link', { name: 'Overview' })).not.toHaveAttribute('aria-current')

  await page.goto('/acme/web')
  await expect(page.getByRole('heading', { name: 'web', exact: true })).toBeVisible()
  await expect(page.getByText('Project', { exact: true })).toBeVisible()
  // Its tabs show only for pages that exist: Settings, for those who manage it.
  await expect(tabs.getByRole('link', { name: 'Runs' })).toHaveAttribute('aria-current', 'page')
  await tabs.getByRole('link', { name: 'Settings' }).click()
  await expect(page).toHaveURL(/\/acme\/web\/settings$/)
  await expect(page.getByRole('heading', { name: 'Visibility' })).toBeVisible()
})

test('r reruns the failed jobs of the selected run', async ({ page }) => {
  await signIn(page)
  await page.goto('/acme/api?status=failed')
  await expect(rows(page)).toHaveCount(1)
  await page.keyboard.press('j')
  const rerun = page.waitForResponse((r) => r.url().endsWith('/rerun'))
  await page.keyboard.press('r')
  expect((await rerun).status()).toBe(200)
})

async function repoOf(page: Page, project: string): Promise<string> {
  const r = await page.request.get('/api/v1/orgs/acme/projects', { headers: admin(info()) })
  const list = await r.json()
  return list.projects.find((p: { name: string }) => p.name === project).repo_url
}
