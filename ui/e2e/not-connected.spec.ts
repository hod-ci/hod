// A Not connected project (design/connect-repository.md, section 6):
// ui_e2e adds acme/infra as project infra, then removes it from the fake
// GitHub App's repositories with a webhook. Its card has a badge whose
// tooltip says why, and its page says so above its runs, with the App's
// install page.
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

test('a project the GitHub App lost says it is Not connected', async ({ page }) => {
  await signIn(page)
  const card = page.getByRole('listitem').filter({ has: page.getByRole('link', { name: 'infra' }) })
  const badge = card.getByRole('button', { name: /Not connected/ })
  await expect(badge).toBeVisible()
  await badge.hover()
  await expect(page.getByText("The GitHub App can't see acme/infra")).toBeVisible()

  await card.getByRole('link', { name: 'infra' }).click()
  await expect(page).toHaveURL(/\/acme\/infra/)
  const notice = page.getByRole('status').filter({ hasText: 'Not connected' })
  await expect(notice).toContainText("removed from the GitHub App's repositories")
  await expect(
    notice.getByRole('link', { name: /Add it to the App's repositories/ }),
  ).toHaveAttribute('href', 'https://github.com/apps/hod-test/installations/new')
})
