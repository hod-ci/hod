// The web UI end to end (`just ui-e2e`): the real server with the UI
// embedded, on a fresh test database (hod-server's ui_e2e example), and
// Chromium. Needs the test Postgres (dev/start-test-services.sh or
// HOD_TEST_DATABASE_URL) and ui/dist built (`just ui-build`).
import { defineConfig, devices } from '@playwright/test'

const port = 5199
// Not in test-results/, which Playwright empties as the tests start.
export const infoFile = new URL('./e2e-server.json', import.meta.url).pathname

export default defineConfig({
  testDir: 'e2e',
  fullyParallel: false,
  workers: 1,
  timeout: 30_000,
  use: { baseURL: `http://127.0.0.1:${port}`, trace: 'retain-on-failure' },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
  webServer: {
    command:
      'cargo run --quiet -p hod-server --features ui,testing --example ui_e2e --manifest-path ../Cargo.toml',
    // Ready when it prints its info, after seeding the org and writing
    // infoFile. Not `url`: Playwright takes whichever comes first, and
    // /healthz answers before the seeding.
    wait: { stdout: /"idp":/ },
    env: { HOD_E2E_PORT: String(port), HOD_E2E_INFO: infoFile },
    timeout: 600_000,
    reuseExistingServer: false,
    stdout: 'ignore',
  },
})
