// Browser tests against a real `elrio serve` over toy runs, which
// crates/cli/tests/ui_fixture.rs prepares (ARCHITECTURE.md §15).
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { defineConfig, devices } from "@playwright/test";

const port = process.env.UI_TEST_PORT ?? "4319";

/** The command for the fixture's test program. CI builds it once, on another
 * machine (.github/scripts/proof.mjs). It is started directly there, because
 * cargo-nextest gives a test a process group of its own, which Playwright
 * would then not stop: it would wait for it for ever. */
function fixtureTest(): string {
  if (!process.env.UI_TEST_PREBUILT) return "cargo test -q -p cli --test ui_fixture --";
  const list = join(import.meta.dirname, "../target/nextest/binaries-metadata.json");
  const programs = JSON.parse(readFileSync(list, "utf8"))["rust-binaries"] as Record<string, { "binary-path": string }>;
  const fixture = programs["cli::ui_fixture"];
  if (!fixture) throw new Error(`${list} has no ui_fixture`);
  return `exec ${fixture["binary-path"]}`;
}

export default defineConfig({
  testDir: "tests",
  timeout: 60_000,
  // One at a time: tests that start runs find theirs as the newest run.
  workers: 1,
  // In CI a test that fails is tried once more, and the report calls it flaky
  // if it then passes: most failures so far were the test's own timing. The
  // Rust tests are not retried (CLAUDE.md).
  retries: process.env.CI ? 1 : 0,
  reporter: process.env.CI ? [["list"], ["html", { open: "never" }]] : "list",
  use: {
    baseURL: `http://127.0.0.1:${port}`,
    trace: "retain-on-failure",
  },
  projects: [{ name: "chromium", use: { ...devices["Desktop Chrome"] } }],
  webServer: {
    command: `${fixtureTest()} --ignored --exact serve_the_ui_fixture --nocapture`,
    cwd: "..",
    env: { UI_TEST_PORT: port },
    url: `http://127.0.0.1:${port}/api/v1/runs`,
    reuseExistingServer: !process.env.CI,
    timeout: 600_000,
    stdout: "ignore",
    stderr: "pipe",
  },
});
