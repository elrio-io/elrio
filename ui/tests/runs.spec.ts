// The runs list (ARCHITECTURE.md §15): one row per run with its
// pipeline and version, status, progress, samples, who started it, when
// and how long it took; filters by status; a running run's row updates.
import { expect, test } from "@playwright/test";
import { fixture, noBrowserErrors, runAt, startRun } from "./fixture";

const row = (run: string) => `[data-run="${run}"]`;

test("a_finished_and_a_running_run_are_listed", async ({ page }) => {
  test.setTimeout(90_000);
  const errors = noBrowserErrors(page);
  const { run, done, release } = await startRun("held");
  await page.goto("/");
  const running = page.locator(row(run));
  await expect(running.locator('[data-field="state"]')).toHaveText("Running");
  const ok = page.locator(row(fixture().runs.ok));
  await expect(ok.locator('[data-field="state"]')).toHaveText("Succeeded");
  await expect(ok).toContainText("3 of 3 steps");
  // Newest first: the running run is above the finished one.
  const ids = await page.locator("[data-run]").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-run")));
  expect(ids.indexOf(run)).toBeLessThan(ids.indexOf(fixture().runs.ok));
  expect(errors).toEqual([]);
  release();
  await done;
});

test("a_running_runs_row_updates_itself", async ({ page }) => {
  test.setTimeout(90_000);
  const { run, done, release } = await startRun("held");
  await page.goto("/");
  const state = page.locator(`${row(run)} [data-field="state"]`);
  await expect(state).toHaveText("Running");
  release();
  await done;
  // No reload: the row changes by itself.
  await expect(state).toHaveText("Succeeded", { timeout: 15_000 });
});

test("the_runs_list_shows_pipeline_status_progress_tasks_and_who", async ({ page }) => {
  await page.goto("/");
  const failed = page.locator(row(fixture().runs.wide_failed));
  await expect(failed.locator('[data-field="pipeline"]')).toHaveText("wide 1.0");
  await expect(failed.locator('[data-field="state"]')).toHaveText("Failed");
  await expect(failed.locator('[role="progressbar"]')).toHaveAttribute("aria-valuenow", "189");
  await expect(failed).toContainText("189 of 193 steps · 3 failed");
  await expect(failed.locator('[data-field="tasks"]')).toHaveText("193");
  await expect(failed.locator('[data-field="by"]')).toHaveText("the operator");
  await expect(failed.locator('[data-field="took"]')).not.toHaveText("–");
  // A run of a spec file, not a catalogue version, is a draft and says so.
  await expect(page.locator(`${row(fixture().runs.ok)} [data-field="pipeline"]`)).toHaveText("toy draft");
  // The row leads to the run.
  await failed.locator('[data-field="pipeline"]').click();
  await expect(page).toHaveURL(new RegExp(`/runs/${runAt("wide_failed")}$`));
});

test("the_runs_list_filters_by_status", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator(row(fixture().runs.ok))).toBeVisible();
  await page.getByRole("button", { name: /^Failed \d+$/ }).click();
  await expect(page.locator(row(fixture().runs.wide_failed))).toBeVisible();
  await expect(page.locator(row(fixture().runs.ok))).toHaveCount(0);
  const states = await page.locator('[data-run] [data-field="state"]').allInnerTexts();
  expect(new Set(states)).toEqual(new Set(["Failed"]));
  await page.getByRole("button", { name: /^All \d+$/ }).click();
  await expect(page.locator(row(fixture().runs.ok))).toBeVisible();
});
