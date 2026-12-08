// "Add repository" end to end (design/connect-repository.md, section 5):
// ui_e2e's fake GitHub App sees acme/site, acme/docs, the archived
// acme/old, and acme/blog, a project already. The dialog opens from the
// org header, from ⌘K and from GitHub's way back (?add=github), lists what
// the App sees, and adds a repository as a project.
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

test('adds a repository the GitHub App can see', async ({ page }) => {
  await signIn(page)
  await page.getByRole('link', { name: 'Add repository' }).click()
  await expect(page).toHaveURL(/\/acme\?add/)
  const dialog = page.getByRole('dialog', { name: 'Add repository' })
  await expect(dialog.getByText('acme/docs')).toBeVisible()
  await expect(dialog.getByText('acme/site')).toBeVisible()
  // Archived: never offered.
  await expect(dialog.getByText('acme/old')).toHaveCount(0)
  await expect(dialog.getByRole('link', { name: /Choose repositories on GitHub/ })).toHaveAttribute(
    'href',
    'https://github.com/apps/hod-test/installations/new',
  )

  await dialog.getByRole('checkbox', { name: /Public/ }).check()
  await dialog.getByRole('button', { name: 'Add acme/site' }).click()
  await expect(dialog.getByRole('link', { name: 'Project site' })).toBeVisible()

  // Closed, the org page lists the new project.
  await page.keyboard.press('Escape')
  await expect(page).toHaveURL(/\/acme$/)
  await expect(page.getByRole('link', { name: 'site', exact: true })).toBeVisible()
  const projects = await page.request.get('/api/v1/orgs/acme/projects')
  const site = (await projects.json()).projects.find((p: { name: string }) => p.name === 'site')
  expect(site.public).toBe(true)
})

test("opens from GitHub's way back and from ⌘K", async ({ page }) => {
  await signIn(page)
  await page.goto('/acme?add=github&installation_id=1&setup_action=update')
  const dialog = page.getByRole('dialog', { name: 'Add repository' })
  await expect(dialog.getByText('acme/docs')).toBeVisible()
  await page.keyboard.press('Escape')
  await expect(page).toHaveURL(/\/acme$/)

  await page.keyboard.press('ControlOrMeta+k')
  await page.keyboard.type('>add repo')
  await page.getByRole('option', { name: 'Add repository' }).click()
  await expect(dialog).toBeVisible()
  await expect(dialog.getByRole('button', { name: 'Refresh the list' })).toBeVisible()
})
