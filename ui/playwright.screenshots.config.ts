// The /style page's screenshots (ui/screenshots/): it needs no data, so it
// is served straight from ui/dist. Screenshots differ between Mac and
// Linux, so they are taken and compared on Linux only (CI's ui job).
import { defineConfig, devices } from "@playwright/test";

const port = process.env.UI_SCREENSHOT_PORT ?? "4400";

export default defineConfig({
  testDir: "screenshots",
  snapshotPathTemplate: "{testDir}/__screenshots__/{arg}{ext}",
  timeout: 60_000,
  reporter: process.env.CI ? [["list"], ["html", { open: "never", outputFolder: "playwright-report-screenshots" }]] : "list",
  use: { baseURL: `http://127.0.0.1:${port}`, viewport: { width: 1280, height: 800 } },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"], viewport: { width: 1280, height: 800 } } }],
  webServer: {
    command: `node scripts/serve-dist.mjs ${port}`,
    url: `http://127.0.0.1:${port}/style`,
    reuseExistingServer: false,
    timeout: 60_000,
  },
});
