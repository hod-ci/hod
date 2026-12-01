// The run page end to end, on the demo run the ui_e2e server triggers and
// its fake runner plays: the graph, the job list, follow mode, the log viewer (opening
// at the first error, #L links, find, live following, a 200,000-row log),
// the first screen's data in the page, and link previews.
import { readFileSync } from 'node:fs'
import { type APIRequestContext, expect, type Page, test } from '@playwright/test'
import { infoFile } from '../playwright.config'

interface Info {
  url: string
  token: string
  project: string
  run: number
}
const info = (): Info => JSON.parse(readFileSync(infoFile, 'utf8'))
const admin = (i: Info) => ({ authorization: `Bearer ${i.token}` })

const runPath = (i: Info) => `/acme/${i.project}/runs/${i.run}`
const jobPath = (i: Info, job: string) => `${runPath(i)}/jobs/${encodeURIComponent(job)}`

async function signIn(page: Page, request: APIRequestContext, i: Info) {
  const r = await request.post('/api/v1/sessions/codes', { headers: admin(i) })
  await page.goto(`/login?code=${(await r.json()).code}`)
  await expect(page).toHaveURL(/\/acme$/)
}

/** Waits until `job` of the demo run is in a state `ok` accepts. */
async function waitJob(
  request: APIRequestContext,
  i: Info,
  job: string,
  ok: (j: { status: string }) => boolean,
) {
  await expect
    .poll(
      async () => {
        const r = await request.get(
          `/api/v1/orgs/acme/projects/${i.project}/runs/${i.run}/jobs/${encodeURIComponent(job)}`,
          {
            headers: admin(i),
          },
        )
        return ok(await r.json())
      },
      { timeout: 60_000 },
    )
    .toBe(true)
}

const ended = (j: { status: string }) => j.status === 'ended'
const log = (page: Page) => page.getByRole('log')
const row = (page: Page, n: number) =>
  page.locator('.log-line').filter({ has: page.locator(`.log-num[data-n="${n}"]`) })

test('a failed run opens on its failed job, at its first error', async ({ page, request }) => {
  const i = info()
  await waitJob(request, i, 'it', ended)
  await signIn(page, request, i)
  await page.goto(runPath(i))
  await expect(page).toHaveURL(/\/jobs\/it\?follow=true$/)
  await expect(page.getByRole('heading', { name: 'it', exact: true })).toBeVisible()
  const error = page.locator('.log-error').filter({ hasText: 'assertion `left == right` failed' })
  await expect(error).toBeInViewport()
  await expect(error).toContainText('crates/kiln-forge/tests/it/github.rs:412:5')
  // e goes from error to error.
  await log(page).focus()
  await page.keyboard.press('e')
  await expect(page).toHaveURL(/#L\d+$/)
  await expect(page.locator('.log-sel')).toContainText('test run failed (exit 101)')
})

test('a live run’s page follows its failure until a job is opened by hand', async ({
  page,
  request,
}) => {
  const i = info()
  // `it` has failed and `test (3)` runs on, so the run is still live.
  await waitJob(request, i, 'it', ended)
  await waitJob(request, i, 'test (3)', (j) => j.status === 'running')
  await signIn(page, request, i)
  await page.goto(runPath(i))
  await expect(page).toHaveURL(/\/jobs\/it\?follow=true$/)
  const follow = page.getByRole('button', { name: 'Follow' })
  await expect(follow).toHaveAttribute('aria-pressed', 'true')
  const depth = await page.evaluate(() => history.length)

  // Opening a job by hand stops following, and the page stays on it.
  await page.getByRole('link', { name: /^lint: / }).click()
  await expect(page).toHaveURL(/\/jobs\/lint$/)
  await expect(follow).toHaveAttribute('aria-pressed', 'false')
  await expect(page.getByRole('heading', { name: 'lint', exact: true })).toBeVisible()

  // Following again goes back to the failure, replacing history entries.
  await follow.click()
  await expect(page).toHaveURL(/\/jobs\/it\?follow=true$/)
  await expect(follow).toHaveAttribute('aria-pressed', 'true')
  expect(await page.evaluate(() => history.length)).toBe(depth + 1)
})

test('#L links open folded groups, and Find searches inside them', async ({ page, request }) => {
  const i = info()
  await waitJob(request, i, 'build', ended)
  await signIn(page, request, i)
  // Row 10 is inside "Downloading crates", which starts folded.
  await page.goto(`${jobPath(i, 'build')}#L10`)
  await expect(row(page, 10)).toBeInViewport()
  await expect(row(page, 10)).toHaveClass(/log-sel/)
  // Fold it again: row 10 goes, its header row stays.
  await page.locator('.log-caret[aria-expanded="true"]').last().click()
  await expect(row(page, 10)).toHaveCount(0)

  await log(page).focus()
  await page.keyboard.press('ControlOrMeta+f')
  await page.getByRole('textbox', { name: 'Find in the whole log' }).fill('crate-30 ')
  await expect(page.getByText('1 of 1', { exact: true })).toBeVisible()
  await expect(page.locator('.log-current .log-hit')).toHaveText('crate-30 ')
  await page.keyboard.press('Escape')
  await expect(page.locator('.log-hit')).toHaveCount(0)
})

test('a running job’s log follows its end, and counts what arrives while scrolled up', async ({
  page,
  request,
}) => {
  const i = info()
  await waitJob(request, i, 'test (3)', (j) => j.status === 'running')
  await signIn(page, request, i)
  await page.goto(jobPath(i, 'test (3)'))
  await expect(page.getByText('Live', { exact: true }).last()).toBeVisible()
  // Enough output to scroll away from (two lines a second).
  await expect
    .poll(() => log(page).evaluate((el) => el.scrollHeight - el.clientHeight), { timeout: 40_000 })
    .toBeGreaterThan(200)
  await log(page).evaluate((el) => {
    el.scrollTop = 0
  })
  const button = page.getByRole('button', { name: /new lines?$/ })
  await expect(button).toBeVisible({ timeout: 10_000 })
  await button.click()
  await expect(button).toHaveCount(0)
  await expect
    .poll(() => log(page).evaluate((el) => el.scrollHeight - el.scrollTop - el.clientHeight))
    .toBeLessThan(20)
})

test('the graph collapses a big matrix, and keys move between jobs', async ({ page, request }) => {
  const i = info()
  await waitJob(request, i, 'build', ended)
  await signIn(page, request, i)
  await page.goto(jobPath(i, 'lint'))
  const matrix = page.getByRole('button', { name: /^test, 8 instances/ })
  await expect(matrix).toBeVisible()
  await matrix.click()
  await expect(page.getByRole('link', { name: /^test \(1\): / })).toBeVisible()
  await page.getByRole('button', { name: /^test/, expanded: true }).click()
  await expect(page.getByRole('link', { name: /^test \(1\): / })).toHaveCount(0)

  // The list view, remembered, and j/k from anywhere.
  await page.getByRole('button', { name: 'list' }).click()
  await expect(page.getByRole('list', { name: 'Jobs' })).toBeVisible()
  await page.locator('body').click({ position: { x: 5, y: 5 } })
  await page.keyboard.press('j')
  await expect(page).toHaveURL(/\/jobs\/publish$/)
  await page.reload()
  await expect(page.getByRole('list', { name: 'Jobs' })).toBeVisible()
  await page.getByRole('button', { name: 'graph' }).click()
})

test('a run page carries its data, so it shows even when the API fails', async ({
  page,
  request,
}) => {
  const i = info()
  await waitJob(request, i, 'it', ended)
  await signIn(page, request, i)
  const html = await (await page.request.get(jobPath(i, 'it'))).text()
  expect(html).toContain('id="kiln-first"')
  // The run and job endpoints refuse: the page still has them.
  await page.route(/\/api\/v1\/orgs\/acme\/projects\/[^/]+\/runs\/\d+(\/jobs\/it)?$/, (r) =>
    r.fulfill({ status: 500 }),
  )
  await page.goto(jobPath(i, 'it'))
  await expect(page.getByRole('heading', { name: 'it', exact: true })).toBeVisible()
  await expect(page.getByRole('heading', { name: new RegExp(`#${i.run}`) })).toBeVisible()
})

test('signed out, a run link previews only what its URL says', async ({ playwright }) => {
  const i = info()
  const anon = await playwright.request.newContext({ baseURL: i.url })
  const html = await (await anon.get(jobPath(i, 'test (3)'))).text()
  const title = `test (3) · acme/${i.project} #${i.run} · Kiln`
  expect(html).toContain(`<title>${title}</title>`)
  expect(html).toContain(`<meta property="og:title" content="${title}" />`)
  expect(html).not.toContain('kiln-first')
  expect(html).not.toMatch(/running|passed|failed/i)
  await anon.dispose()
})

test('a 200,000-row log opens at its end and finds a row in the middle', async ({
  page,
  request,
}) => {
  const i = info()
  await waitJob(request, i, 'bulk', ended)
  await signIn(page, request, i)
  await page.goto(jobPath(i, 'bulk'))
  await expect(page.getByText('200,023 lines')).toBeVisible()
  await expect(page.locator('.log-line').filter({ hasText: 'item-200000' })).toBeInViewport()

  await log(page).focus()
  await page.keyboard.press('ControlOrMeta+f')
  await page.getByRole('textbox', { name: 'Find in the whole log' }).fill('item-123456 ')
  await expect(page.getByText('1 of 1', { exact: true })).toBeVisible()
  await expect(page.locator('.log-current')).toBeInViewport()

  // Frame times while scrolling: logged, not gated (the budget is KIL-159).
  const worst = await log(page).evaluate(async (el) => {
    const times: number[] = []
    let last = performance.now()
    for (let k = 0; k < 60; k++) {
      el.scrollTop += 2_000 * (k % 2 ? -1 : 3)
      await new Promise((r) => requestAnimationFrame(() => r(null)))
      const now = performance.now()
      times.push(now - last)
      last = now
    }
    return Math.max(...times)
  })
  console.log(`bulk log: worst frame while scrolling ${worst.toFixed(1)} ms`)
})
