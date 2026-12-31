import { defineConfig, devices } from "@playwright/test";
// Another local server may hold the default port: set ACCOUNTS_MOCK_PORT.
const port = process.env.ACCOUNTS_MOCK_PORT ?? "4310";
export default defineConfig({
  testDir: "./tests/browser",
  fullyParallel: false,
  workers: 1,
  timeout: 30_000,
  use: { headless: true },
  projects: [
    { name: "chromium", use: { ...devices["Desktop Chrome"] } },
    { name: "firefox", use: { ...devices["Desktop Firefox"] } },
    { name: "webkit", use: { ...devices["Desktop Safari"] } }
  ],
  webServer: { command: "node tests/mock-server.mjs", url: `http://localhost:${port}/health`, reuseExistingServer: false },
  reporter: [["list"]]
});
