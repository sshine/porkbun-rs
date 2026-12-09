// The Playwright runner, from the flake: no package.json, no npm script.
//
// Two servers: a deterministic fixture daemon, and the real domain-service
// serving the real wasm bundle. The fixture advances a job through
// queued -> running -> done so the suite can assert the live states.
import { defineConfig, devices } from "@playwright/test";

const WEB_URL = "http://127.0.0.1:18081";
const FIXTURE_URL = "http://127.0.0.1:18080";
const HEALTH_URL = "http://127.0.0.1:18082/healthz";

export default defineConfig({
  testDir: "./tests",
  outputDir: "./test-results",
  // One fixture, one job id sequence: parallel workers would race each
  // other's reads. The suite is small; the wall clock does not suffer.
  fullyParallel: false,
  workers: 1,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  reporter: [
    ["list"],
    ["html", { outputFolder: "playwright-report", open: "never" }],
  ],
  use: {
    baseURL: WEB_URL,
    trace: "on-first-retry",
    // The Nix build sandbox has no usable /dev/shm and runs Chromium as a
    // non-root build user; both flags are the standard headless-CI pair.
    launchOptions: {
      args: [
        "--no-sandbox",
        "--disable-setuid-sandbox",
        "--disable-dev-shm-usage",
        "--disable-gpu",
        "--no-zygote",
      ],
    },
  },
  projects: [
    {
      name: "chromium",
      use: {
        ...devices["Desktop Chrome"],
        channel: process.env.PW_HEADED ? undefined : "chromium-headless-shell",
      },
    },
  ],
  webServer: [
    {
      command: "node fixture-daemon.mjs",
      cwd: __dirname,
      url: `${FIXTURE_URL}/healthz`,
      reuseExistingServer: !process.env.CI,
      timeout: 30_000,
      stdout: "pipe",
      stderr: "pipe",
    },
    {
      command: "bash serve-web.sh",
      cwd: __dirname,
      url: HEALTH_URL,
      reuseExistingServer: !process.env.CI,
      timeout: 30_000,
      stdout: "pipe",
      stderr: "pipe",
    },
  ],
});
