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
  await expect(ok).toContainText("3 of 3 tasks");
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
  await expect(failed).toContainText("189 of 193 tasks · 3 failed");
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

test("every_run_can_be_reached_and_the_counts_are_of_all_of_them", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const every: string[] = [];
  for (let before = ""; ; ) {
    const res = await fetch(`${fixture().url}/api/v1/runs?limit=200${before && `&before=${before}`}`);
    const got = (await res.json()) as { run_id: string }[];
    every.push(...got.map((r) => r.run_id));
    if (got.length < 200) break;
    before = got.at(-1)?.run_id ?? "";
  }
  expect(every.length).toBeGreaterThan(50);
  await page.goto("/");
  await expect(page.locator("[data-run]")).toHaveCount(50);
  await expect(page.getByRole("button", { name: `All ${every.length}`, exact: true })).toBeVisible();
  await expect(page.locator(row(fixture().runs.oldest))).toHaveCount(0);
  const older = page.getByRole("button", { name: /^Show \d+ older/ });
  while (await older.isVisible()) {
    const shown = await page.locator("[data-run]").count();
    await older.click();
    await expect.poll(() => page.locator("[data-run]").count()).toBeGreaterThan(shown);
  }
  // Every run once, in the server's order.
  const ids = await page.locator("[data-run]").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-run")));
  expect(ids).toEqual(every);
  await expect(page.locator(row(fixture().runs.oldest)).locator('[data-field="state"]')).toHaveText("Failed");
  expect(errors).toEqual([]);
});

test("a_run_that_newer_ones_push_off_the_first_page_stays_and_keeps_up", async ({ page }) => {
  // The server's answers are made up: starting 51 runs takes minutes.
  const made = (n: number, state = "succeeded") => ({
    run_id: `run-${n}`,
    number: `TOY-${n}`,
    project: null,
    title: null,
    plan_hash: null,
    started_ms: 1_800_000_000_000 + n,
    ended_ms: state === "running" ? null : 1_800_000_001_000 + n,
    state,
    steps: { total: 1, pending: 0, queued: 0, running: 0, done: 1, reused: 0, failed: 0, skipped: 0, cancelled: 0 },
    reuse_from: null,
    pipeline: "toy",
    started_by: null,
    approved_by: null,
    pipeline_version: null,
  });
  let all = Array.from({ length: 60 }, (_, i) => made(60 - i, i === 49 ? "running" : "succeeded"));
  await page.route("**/api/v1/runs?*", async (route) => {
    const q = new URL(route.request().url()).searchParams;
    const from = q.get("before") ? all.findIndex((r) => r.run_id === q.get("before")) + 1 : 0;
    await route.fulfill({ json: all.slice(from, from + Number(q.get("limit") ?? 50)) });
  });
  await page.route("**/api/v1/runs/counts*", (route) =>
    route.fulfill({ json: { total: all.length, running: 0, succeeded: all.length, failed: 0, cancelled: 0, lost: 0 } }),
  );
  await page.goto("/");
  await expect(page.locator("[data-run]")).toHaveCount(50);
  await page.getByRole("button", { name: "Show 10 older runs" }).click();
  await expect(page.locator("[data-run]")).toHaveCount(60);
  await expect(page.locator(`${row("run-11")} [data-field="state"]`)).toHaveText("Running");
  // Two more start, so run-11 is no longer on the first page. It then ends.
  all = [made(62), made(61), ...all.map((r) => (r.run_id === "run-11" ? made(11) : r))];
  await expect(page.locator("[data-run]")).toHaveCount(62, { timeout: 15_000 });
  await expect(page.locator(`${row("run-11")} [data-field="state"]`)).toHaveText("Succeeded", { timeout: 15_000 });
  const ids = await page.locator("[data-run]").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-run")));
  expect(ids).toEqual(all.map((r) => r.run_id));
});

test("a_status_filter_finds_runs_older_than_the_first_page", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator("[data-run]")).toHaveCount(50);
  await page.getByRole("button", { name: /^Failed \d+$/ }).click();
  await expect(page.locator(row(fixture().runs.oldest))).toBeVisible();
  // The number on the filter is how many it finds.
  const label = await page.getByRole("button", { name: /^Failed \d+$/ }).innerText();
  expect(label).toBe(`Failed ${await page.locator("[data-run]").count()}`);
});

test("a_stopped_run_is_cancelled_in_the_list_like_the_others_and_has_a_filter", async ({ page }) => {
  test.setTimeout(90_000);
  const { run, done } = await startRun("held");
  await fetch(`${fixture().url}/api/v1/runs/${run}/stop`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ by: { type: "web_page" } }),
  });
  await done;
  await page.goto("/");
  await expect(page.locator(`${row(run)} [data-field="state"]`)).toHaveText("Cancelled");
  await page.getByRole("button", { name: /^Cancelled \d+$/ }).click();
  await expect(page.locator(row(run))).toBeVisible();
  await expect(page.locator(row(fixture().runs.ok))).toHaveCount(0);
  // Its page says that the step was cancelled, not that it still waits.
  await page.goto(`/runs/${run}`);
  await expect(page.getByText("1 cancelled", { exact: true })).toBeVisible();
  await expect(page.getByText(/waiting or not run/)).toHaveCount(0);
});

test("a_runs_name_and_title_are_whole_on_a_laptop_and_dates_have_their_year", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  const title = "Compound 12, corrected annotation, batch 3";
  await page.route("**/api/v1/runs?*", async (route) => {
    const response = await route.fetch();
    const got = (await response.json()) as { run_id: string }[];
    await route.fulfill({ response, json: got.map((r) => (r.run_id === fixture().runs.wide_ok ? { ...r, title, number: "EXPRESSION-DRAFT-13" } : r)) });
  });
  await page.goto("/");
  const wide = page.locator(row(fixture().runs.wide_ok));
  await expect(wide.locator('[data-field="title"]')).toHaveText(title);
  const cut = await wide.locator('[data-field="title"]').evaluate((el) => el.scrollWidth > el.clientWidth + 1 || el.scrollHeight > el.clientHeight + 1);
  expect(cut).toBe(false);
  // The name is on one line.
  const lines = await wide.locator('[data-field="number"]').evaluate((el) => el.getClientRects().length);
  expect(lines).toBe(1);
  await expect(wide.locator('[data-field="started"]')).toHaveText(new RegExp(`^\\d+ \\w+ ${new Date().getFullYear()}, \\d\\d:\\d\\d$`));
  await page.unrouteAll({ behavior: "ignoreErrors" });
});
