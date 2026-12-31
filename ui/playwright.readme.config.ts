// The README's pictures of the web UI (docs/images/), taken by
// `pnpm --filter ui readme:pictures` from sample runs that
// crates/cli/tests/readme_samples.rs prepares. Not a test, and not run in CI:
// the pictures have dates and times in them, so no two sets are the same.
import { defineConfig, devices } from "@playwright/test";

const port = process.env.README_PORT ?? "4340";

export default defineConfig({
  testDir: "readme",
  timeout: 240_000,
  workers: 1,
  reporter: "list",
  use: { baseURL: `http://127.0.0.1:${port}` },
  // GitHub shows the README about 840 pixels wide. At 1.5 the pictures have
  // twice as many or more, for sharp screens, and stay small files.
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"], deviceScaleFactor: 1.5 } }],
  webServer: {
    command: "cargo test -q -p cli --test readme_samples -- --ignored --exact serve_the_readme_samples --nocapture",
    cwd: "..",
    env: { README_PORT: port },
    url: `http://127.0.0.1:${port}/`,
    // Never one that is up already: its runs would be in the list twice.
    reuseExistingServer: false,
    timeout: 600_000,
    stdout: "ignore",
    stderr: "pipe",
  },
});
