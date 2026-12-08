// ⌘K end to end (design/ui.md, section 5): search scoped to the current
// project, removing the scope, actions after `>`, and opening in a new tab.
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

const palette = (page: Page) =>
  page.getByRole('combobox', { name: /Search runs, jobs and projects/ })

test('search runs and jobs in the project, then everywhere', async ({ page }) => {
  await signIn(page)
  await page.goto('/acme/api')
  await expect(page.getByRole('heading', { name: 'api', exact: true })).toBeVisible()
  await page.keyboard.press('ControlOrMeta+k')
  await expect(palette(page)).toBeFocused()
  await expect(page.getByRole('button', { name: 'Search all of acme' })).toBeVisible()
  await palette(page).fill('webhook')
  await expect(
    // The run, and its failed job "it" ("it in #2 …") once the job search answers.
    page.getByRole('option', { name: /#2 +Retry webhook deliveries on 502/ }).first(),
  ).toBeVisible()

  // Scoped to api: web's runs aren't found until the scope goes.
  await palette(page).fill('lazy')
  await expect(page.getByText('Nothing matches')).toBeVisible()
  await palette(page).fill('')
  await page.keyboard.press('Backspace')
  await expect(page.getByRole('button', { name: 'Search all of acme' })).toHaveCount(0)
  // The demo run (named after its commit, "commit") has a failed job, it.
  await palette(page).fill('commit')
  await expect(page.getByRole('option', { name: /^Failed it in #/ }).first()).toBeVisible()
  await palette(page).fill('lazy')
  await expect(
    page.getByRole('option', { name: /Lazy-load the product images/ }).first(),
  ).toBeVisible()
  await page.keyboard.press('Enter')
  await expect(page).toHaveURL(/\/acme\/web\/runs\/\d+/)
})

test('actions after >, and the top bar opens it too', async ({ page, context }) => {
  await signIn(page)
  await page.getByRole('button', { name: /Search runs, jobs, projects/ }).click()
  await palette(page).fill('> light')
  await expect(page.getByRole('option')).toHaveCount(1)
  await page.keyboard.press('Enter')
  await expect(page.locator('html')).toHaveAttribute('data-theme', 'light')

  // ⌘↵ opens a result in a new tab and keeps the palette.
  await page.keyboard.press('ControlOrMeta+k')
  await palette(page).fill('#1')
  await expect(page.getByRole('option').first()).toBeVisible()
  const tab = context.waitForEvent('page')
  await page.keyboard.press('ControlOrMeta+Enter')
  await expect((await tab).url()).toMatch(/\/runs\/1$/)
})
