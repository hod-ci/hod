// The app shell end to end: signing in with `kiln ui`'s code, the
// projects home kept live by the event stream, the theme, signing out,
// and signing in with the token.
import { readFileSync } from 'node:fs'
import { type APIRequestContext, expect, test } from '@playwright/test'
import { infoFile } from '../playwright.config'

interface Info {
  url: string
  token: string
  repo_url: string
  sha: string
  /** The demo run's project. */
  project: string
}
const info = (): Info => JSON.parse(readFileSync(infoFile, 'utf8'))

const admin = (i: Info) => ({ authorization: `Bearer ${i.token}` })

async function loginCode(request: APIRequestContext, i: Info): Promise<string> {
  const r = await request.post('/api/v1/sessions/codes', { headers: admin(i) })
  expect(r.status()).toBe(201)
  return (await r.json()).code
}

test('signed in by a code, the home shows runs as they happen', async ({ page, request }) => {
  const i = info()
  await page.goto(`/login?code=${await loginCode(request, i)}`)
  await expect(page).toHaveURL(/\/acme$/)
  await expect(page.getByRole('heading', { name: 'Projects' })).toBeVisible()
  // The demo run's project (run.spec.ts) is there from the start.
  await expect(page.getByRole('link', { name: new RegExp(i.project) }).first()).toBeVisible()
  await expect(page.getByText('Live', { exact: true })).toBeVisible()
  await expect(page.getByText('AGPL-3.0-only')).toBeVisible()

  // A run starts elsewhere: its project and state appear without a reload.
  const r = await request.post('/api/v1/orgs/acme/runs', {
    headers: admin(i),
    data: { repo_url: i.repo_url, sha: i.sha },
  })
  expect(r.status(), await r.text()).toBe(201)
  const run = await r.json()
  const name = page.getByRole('link', { name: run.project, exact: true })
  const card = page.getByRole('listitem').filter({ has: name })
  await expect(card).toBeVisible()
  await expect(card.getByText('Waiting', { exact: true })).toBeVisible()

  // Cancelled elsewhere: the state follows.
  const c = await request.post(
    `/api/v1/orgs/acme/projects/${run.project}/runs/${run.number}/cancel`,
    {
      headers: admin(i),
    },
  )
  expect(c.ok()).toBe(true)
  await expect(card.getByText('Cancelled', { exact: true })).toBeVisible()

  // The project's page lists the run.
  await name.click()
  await expect(page.getByRole('heading', { name: run.project })).toBeVisible()
  await expect(page.getByText(`#${run.number}`, { exact: true }).first()).toBeVisible()
})

test('the theme menu, signing out, and signing in with the token', async ({ page, request }) => {
  const i = info()
  await page.goto(`/login?code=${await loginCode(request, i)}`)
  await expect(page).toHaveURL(/\/acme$/)

  await page.getByRole('button', { name: 'Account' }).click()
  await page.getByRole('menuitemradio', { name: 'Light' }).click()
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'light')
  await page.reload()
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'light')

  await page.getByRole('button', { name: 'Account' }).click()
  await page.getByRole('menuitem', { name: 'Sign out' }).click()
  await expect(page).toHaveURL(/\/login/)
  // Signed out, the org shows its public projects only, and offers to sign in;
  // a private project's page sends to /login.
  await page.goto('/acme')
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible()
  await page.goto('/acme/api')
  await expect(page).toHaveURL(/\/login\?next=/)

  // A used code says so.
  await page.goto('/login?code=kiln_login_0000')
  await expect(page.getByRole('alert')).toContainText('Sign-in links work once')

  // With a provider configured, the admin token is folded away.
  await page.getByText('Other ways to sign in').click()
  await page.getByLabel('Admin token').fill('wrong')
  await page.getByRole('button', { name: 'Sign in' }).click()
  await expect(page.getByRole('alert')).toContainText("isn't the server's admin token")
  await page.getByLabel('Admin token').fill(i.token)
  await page.getByRole('button', { name: 'Sign in' }).click()
  await expect(page).toHaveURL(/\/acme$/)
})
