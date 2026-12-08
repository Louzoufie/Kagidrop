import { defineConfig, devices } from "@playwright/test";

const EXAMPLE_WORKER_PUBKEY_ED25519 =
  "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c";

const PLAYWRIGHT_WEB_PORT = process.env.PLAYWRIGHT_WEB_PORT ?? "13002";
const PLAYWRIGHT_BASE_URL = `http://127.0.0.1:${PLAYWRIGHT_WEB_PORT}`;

export default defineConfig({
  testDir: "./e2e",
  testMatch: "**/*.spec.ts",
  fullyParallel: false,
  workers: 1,
  retries: 0,
  timeout: 60_000,
  expect: {
    timeout: 10_000,
  },
  reporter: [
    ["list"],
    ["html", { open: "never", outputFolder: "playwright-report" }],
  ],
  outputDir: "test-results",
  use: {
    baseURL: PLAYWRIGHT_BASE_URL,
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
    actionTimeout: 10_000,
  },
  projects: [
    {
      name: "chromium-desktop",
      use: {
        ...devices["Desktop Chrome"],
        viewport: { width: 1440, height: 900 },
      },
    },
    {
      name: "chromium-mobile",
      use: {
        ...devices["Pixel 5"],
        viewport: { width: 375, height: 812 },
        hasTouch: true,
        isMobile: true,
      },
    },
    {
      name: "firefox-desktop",
      use: {
        ...devices["Desktop Firefox"],
        viewport: { width: 1440, height: 900 },
      },
    },
    {
      name: "webkit-desktop",
      use: {
        ...devices["Desktop Safari"],
        viewport: { width: 1440, height: 900 },
      },
    },
  ],
  webServer: {
    command: "node scripts/start-playwright-web.mjs",
    url: `${PLAYWRIGHT_BASE_URL}/`,
    reuseExistingServer: false,
    timeout: 30_000,
    env: {
      PORT: PLAYWRIGHT_WEB_PORT,
      HOSTNAME: "127.0.0.1",
      NODE_ENV: "production",
      KAGIDROP_ENV: "development",
      NEXT_PUBLIC_WORKER_PUBKEY_ED25519:
        process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 ??
        EXAMPLE_WORKER_PUBKEY_ED25519,
    },
  },
});
