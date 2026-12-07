// Users, roles and their pages end to end (design/auth.md, phase A4):
// signing in through an OIDC provider, a viewer's read-only screens, an
// owner's settings, joining through an invite link, personal tokens on
// /account, and a public project read signed out. ui_e2e configures a fake
// provider `idp` (who signs in next is set with its /next) and a role rule
// making `olga` an owner and `vic` a viewer of acme; `web` is public.
import { readFileSync } from 'node:fs'
import { expect, type Page, test } from '@playwright/test'
import { infoFile } from '../playwright.config'

interface Info {
  url: string
  idp: string
}
const info = (): Info => JSON.parse(readFileSync(infoFile, 'utf8'))

/** Signs in through the provider as `sub`, landing on `next`. */
async function signInAs(page: Page, sub: string, name: string, next = '/') {
  const r = await page.request.post(`${info().idp}/next`, {
    data: { sub, name, preferred_username: sub },
  })
  expect(r.status()).toBe(204)
  await page.goto(`/login?next=${encodeURIComponent(next)}`)
  await page.getByRole('link', { name: 'Continue with Idp' }).click()
}

test('signing in through a provider gives the role the rule says', async ({ page }) => {
  await signInAs(page, 'olga', 'Olga')
  await expect(page).toHaveURL(/\/acme$/)
  await expect(page.getByRole('link', { name: 'Settings' })).toBeVisible()
  await page.getByRole('button', { name: 'Account' }).click()
  await expect(page.getByRole('menuitem', { name: 'Your account' })).toBeVisible()
})

test("a viewer reads, but can't act or open settings", async ({ page }) => {
  await signInAs(page, 'vic', 'Vic')
  await expect(page).toHaveURL(/\/acme$/)
  // No Settings tab for a viewer.
  await expect(page.getByRole('link', { name: 'Overview', exact: true })).toBeVisible()
  await expect(page.getByRole('link', { name: 'Settings' })).toHaveCount(0)

  // Run pipeline is there, disabled, and says why.
  await page.goto('/acme/api')
  const run = page.getByRole('button', { name: /Run pipeline/ })
  await expect(run).toHaveAttribute('aria-disabled', 'true')
  await run.hover()
  await expect(page.getByText('Needs the run role on api. Ask an owner of acme.')).toBeVisible()

  // ⌘K offers no actions it can't take.
  await page.keyboard.press('Control+k')
  await page.keyboard.type('>run pipeline')
  await expect(page.getByRole('option', { name: /Run pipeline/ })).toHaveCount(0)
  await page.keyboard.press('Escape')

  // Settings by URL say what they need.
  await page.goto('/acme/settings')
  await expect(page.getByText('Needs the owner role in acme.', { exact: false })).toBeVisible()
})

test('an owner invites someone, who joins through the link', async ({ page, browser }) => {
  await signInAs(page, 'olga', 'Olga', '/acme/settings/members')
  await expect(page.getByRole('heading', { name: 'Invite links' })).toBeVisible()
  await page.getByLabel('Role', { exact: true }).selectOption('member')
  await page.getByRole('button', { name: 'Make an invite link' }).click()
  const link = (await page.getByTestId('secret').textContent()) ?? ''
  expect(link).toMatch(/\/invite#hod_inv_/)

  // Someone new, in another browser: signed out, the link sends them to
  // sign in and back, then they join.
  const other = await browser.newContext()
  const newbie = await other.newPage()
  await newbie.goto(link.replace(/^https?:\/\/[^/]+/, ''))
  await expect(newbie).toHaveURL(/\/invite$/)
  const r = await newbie.request.post(`${info().idp}/next`, {
    data: { sub: 'nina', name: 'Nina', preferred_username: 'nina' },
  })
  expect(r.status()).toBe(204)
  await newbie.getByRole('link', { name: 'Sign in' }).click()
  await newbie.getByRole('link', { name: 'Continue with Idp' }).click()
  await expect(newbie).toHaveURL(/\/invite$/)
  await newbie.getByRole('button', { name: 'Join' }).click()
  await expect(newbie.getByRole('heading', { name: "You're in acme" })).toBeVisible()
  await expect(newbie.getByText("You're a member of acme.")).toBeVisible()
  await other.close()

  // The owner sees Nina, and the invite used up.
  await page.reload()
  await expect(page.getByTestId('member-Nina')).toBeVisible()
  await expect(page.getByText('used up')).toBeVisible()

  // The audit log says so, in words.
  await page.getByRole('link', { name: 'Audit log' }).click()
  await page.getByLabel('What').selectOption('Members and invites')
  await expect(page).toHaveURL(/group=Members/)
  await expect(
    page.getByTestId('audit-event').filter({ hasText: 'Nina joined through an invite link' }),
  ).toBeVisible()
})

test('a personal token is made on /account and shown once', async ({ page }) => {
  await signInAs(page, 'olga', 'Olga', '/account')
  await expect(page.getByRole('heading', { name: 'Personal tokens' })).toBeVisible()
  await page.getByRole('button', { name: 'New token' }).click()
  await page.getByLabel('Name').fill('laptop')
  await page.getByRole('button', { name: 'Make the token' }).click()
  await expect(page.getByTestId('secret')).toHaveText(/^hod_pat_/)
  await expect(page.getByTestId('token-laptop')).toBeVisible()
  await page.getByRole('button', { name: 'Done' }).click()
  await expect(page.getByTestId('secret')).toHaveCount(0)
  await page.getByTestId('token-laptop').getByRole('button', { name: 'Revoke' }).click()
  await expect(page.getByTestId('token-laptop')).toHaveCount(0)
})

test('signed out, a public project reads and a private one asks to sign in', async ({ page }) => {
  await page.goto('/acme/web')
  await expect(page.getByRole('heading', { name: 'web', exact: true })).toBeVisible()
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible()
  await expect(page.getByRole('button', { name: /Run pipeline/ })).toHaveCount(0)
  await expect(page.locator('main li a[href*="/runs/"]').first()).toBeVisible()

  await page.goto('/acme/api')
  await expect(page).toHaveURL(/\/login/)
})

test('a server admin with no role joins the org as owner, then logs the CLI in', async ({
  page,
}) => {
  await signInAs(page, 'ada', 'Ada', '/acme/settings/members')
  const join = page.getByRole('button', { name: 'Join acme as owner' })
  await expect(join).toBeVisible()
  await expect(page.getByTestId('member-Ada')).toHaveCount(0)

  // hod login's consent page, as the CLI opens it; Approve would go to the
  // CLI on 127.0.0.1, so the test stops before it.
  await page.goto('/cli-login?port=40000&state=s&code_challenge=c&name=laptop&org=acme')
  await expect(page.getByRole('button', { name: 'Approve' })).toHaveCount(0)
  await join.click()
  await expect(page.getByRole('button', { name: 'Approve' })).toBeVisible()
  await expect(page.getByText('whatever your role (owner) allows')).toBeVisible()

  await page.goto('/acme/settings/members')
  await expect(page.getByTestId('member-Ada')).toBeVisible()
  await expect(join).toHaveCount(0)
})

test("signed out, / opens the server's org", async ({ page }) => {
  await page.goto('/')
  await expect(page).toHaveURL(/\/acme$/)
  await expect(page.getByRole('link', { name: 'web', exact: true }).first()).toBeVisible()
  await expect(page.getByRole('button', { name: 'Sign in' })).toBeVisible()
})
