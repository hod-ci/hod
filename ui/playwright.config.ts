// The web UI end to end (`just ui-e2e`): the real server with the UI
// embedded, on a fresh test database (kiln-server's ui_e2e example), and
// Chromium. Needs the test Postgres (dev/start-test-services.sh or
// KILN_TEST_DATABASE_URL) and ui/dist built (`just ui-build`).
import { defineConfig, devices } from '@playwright/test'

const port = 5199
export const infoFile = new URL('./test-results/e2e-server.json', import.meta.url).pathname

export default defineConfig({
  testDir: 'e2e',
  fullyParallel: false,
  workers: 1,
  timeout: 30_000,
  use: { baseURL: `http://127.0.0.1:${port}`, trace: 'retain-on-failure' },
  projects: [{ name: 'chromium', use: { ...devices['Desktop Chrome'] } }],
  webServer: {
    command:
      'cargo run --quiet -p kiln-server --features ui,testing --example ui_e2e --manifest-path ../Cargo.toml',
    url: `http://127.0.0.1:${port}/healthz`,
    env: { KILN_E2E_PORT: String(port), KILN_E2E_INFO: infoFile },
    timeout: 600_000,
    reuseExistingServer: false,
    stdout: 'ignore',
  },
})
