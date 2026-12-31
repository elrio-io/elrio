// The runs list (ARCHITECTURE.md §15): one row per run with its
// pipeline and version, status, how far it got, who started it, when and
// how long it took; search, filters and order, kept in the address; a
// running run's row updates; and New run.
import { expect, test, type Page } from "@playwright/test";
import { fixture, noBrowserErrors, runAt, startRun } from "./fixture";

const status = (page: Page) => page.getByRole("combobox", { name: "Status" });
const howMany = (page: Page) => page.locator('[data-field="how-many"]');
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
  // It did every task, so the row doesn't say so.
  await expect(ok.locator('[data-field="progress"]')).toHaveCount(0);
  await expect(running.locator('[data-field="progress"]')).toHaveText(/^\d+ of \d+ tasks?/);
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
  await expect(failed.locator('[data-field="progress"]')).toHaveText("189 of 193 tasks, 3 failed");
  await expect(failed.locator('[data-field="by"]')).toHaveText("a person");
  await expect(failed.locator('[data-field="took"]')).not.toHaveText("–");
  // A run of a spec file, not a catalogue version, is a draft and says so.
  await expect(page.locator(`${row(fixture().runs.ok)} [data-field="pipeline"]`)).toHaveText("toy draft");
  // The row leads to the run.
  await failed.locator('[data-field="number"]').click();
  await expect(page).toHaveURL(new RegExp(`/runs/${runAt("wide_failed")}$`));
});

test("the_runs_list_filters_by_status", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator(row(fixture().runs.ok))).toBeVisible();
  await status(page).selectOption("failed");
  await expect(page.locator(row(fixture().runs.wide_failed))).toBeVisible();
  await expect(page.locator(row(fixture().runs.ok))).toHaveCount(0);
  const states = await page.locator('[data-run] [data-field="state"]').allInnerTexts();
  expect(new Set(states)).toEqual(new Set(["Failed"]));
  await status(page).selectOption("");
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
  await expect(howMany(page)).toHaveText(`${every.length} runs`);
  await expect(page.locator(row(fixture().runs.oldest))).toHaveCount(0);
  while (await older(page).isVisible()) {
    const shown = await page.locator("[data-run]").count();
    await older(page).click();
    await expect.poll(() => page.locator("[data-run]").count()).toBeGreaterThan(shown);
  }
  // Every run once, in the server's order.
  const ids = await page.locator("[data-run]").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-run")));
  expect(ids).toEqual(every);
  await expect(page.locator(row(fixture().runs.oldest)).locator('[data-field="state"]')).toHaveText("Failed");
  expect(errors).toEqual([]);
});

/** A made-up run: starting more runs than fit on a page takes minutes. */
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
  verdict: null as unknown,
});
type Made = ReturnType<typeof made>;
/** Run `n` down to run 1, each at the state that `at` gives it. */
const many = (n: number, at: (n: number) => string = () => "succeeded") => Array.from({ length: n }, (_, i) => made(n - i, at(n - i)));

/** Answers the list and the counts from `all`, as the server does. */
async function answerFrom(page: Page, all: () => Made[]) {
  await page.route("**/api/v1/runs?*", async (route) => {
    const q = new URL(route.request().url()).searchParams;
    const from = q.get("before") ? all().findIndex((r) => r.run_id === q.get("before")) + 1 : 0;
    const at = all().slice(from).filter((r) => !q.get("state") || r.state === q.get("state"));
    await route.fulfill({ json: at.slice(0, Math.min(200, Number(q.get("limit") ?? 50))) });
  });
  await page.route("**/api/v1/runs/counts*", (route) => {
    const of = (state: string) => all().filter((r) => r.state === state).length;
    const [running, succeeded, failed, cancelled, lost] = ["running", "succeeded", "failed", "cancelled", "lost"].map(of);
    return route.fulfill({ json: { total: all().length, running, succeeded, failed, cancelled, lost } });
  });
}
const listed = (page: Page) => page.locator("[data-run]").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-run")));
const older = (page: Page) => page.getByRole("button", { name: /^Show \d+ more/ });

test("a_run_that_newer_ones_push_off_the_first_page_stays_and_keeps_up", async ({ page }) => {
  let all = many(60, (n) => (n === 11 ? "running" : "succeeded"));
  await answerFrom(page, () => all);
  await page.goto("/");
  await expect(page.locator("[data-run]")).toHaveCount(50);
  await page.getByRole("button", { name: "Show 10 more runs" }).click();
  await expect(page.locator("[data-run]")).toHaveCount(60);
  await expect(page.locator(`${row("run-11")} [data-field="state"]`)).toHaveText("Running");
  // Two more start, so run-11 is no longer on the first page. It then ends.
  all = [made(62), made(61), ...all.map((r) => (r.run_id === "run-11" ? made(11) : r))];
  await expect(page.locator("[data-run]")).toHaveCount(62, { timeout: 15_000 });
  await expect(page.locator(`${row("run-11")} [data-field="state"]`)).toHaveText("Succeeded", { timeout: 15_000 });
  expect(await listed(page)).toEqual(all.map((r) => r.run_id));
});

test("an_older_run_that_ends_joins_the_filter_it_now_belongs_to_and_leaves_the_other", async ({ page }) => {
  // Both run-15 and run-6 started before the newest 50.
  let all = many(71, (n) => (n === 15 ? "running" : "succeeded"));
  await answerFrom(page, () => all);
  await page.goto("/");
  await status(page).selectOption({ label: "Succeeded (70)" });
  await page.getByRole("button", { name: "Show 20 more runs" }).click();
  await expect(page.locator("[data-run]")).toHaveCount(70);
  all = many(71);
  await expect(page.locator(row("run-15"))).toBeVisible({ timeout: 15_000 });
  expect(await listed(page)).toEqual(all.map((r) => r.run_id));

  all = many(70, (n) => (n % 7 === 0 ? "succeeded" : "running"));
  await page.reload();
  await status(page).selectOption({ label: "Running (60)" });
  await older(page).click();
  await expect(page.locator("[data-run]")).toHaveCount(60);
  all = all.map((r) => (r.run_id === "run-6" ? made(6) : r));
  await expect(page.locator(row("run-6"))).toHaveCount(0, { timeout: 15_000 });
});

test("a_verdict_given_to_an_older_run_shows_while_the_list_is_open", async ({ page }) => {
  let all = many(60);
  await answerFrom(page, () => all);
  await page.goto("/");
  await older(page).click();
  await expect(page.locator("[data-run]")).toHaveCount(60);
  all = all.map((r) => (r.run_id === "run-3" ? { ...r, verdict: { verdict: { type: "rejected", reason: "swapped" }, by: null, ts_ms: 1 } } : r));
  await expect(page.locator(row("run-3"))).toContainText("Rejected", { timeout: 15_000 });
});

test("no_run_is_left_out_when_more_than_a_page_of_them_starts_at_once", async ({ page }) => {
  let all = many(60);
  await answerFrom(page, () => all);
  await page.goto("/");
  await older(page).click();
  await expect(page.locator("[data-run]")).toHaveCount(60);
  all = many(430);
  await expect(page.locator("[data-run]").first()).toHaveAttribute("data-run", "run-430", { timeout: 15_000 });
  // As many as are shown, with none missing between the new and the old.
  const ids = await listed(page);
  expect(ids).toEqual(all.slice(0, ids.length).map((r) => r.run_id));
  // More rows than the server sends in one answer.
  while (await older(page).isVisible()) {
    const shown = (await listed(page)).length;
    await older(page).click();
    await expect.poll(async () => (await listed(page)).length).toBeGreaterThan(shown);
  }
  expect(await listed(page)).toEqual(all.map((r) => r.run_id));
});

test("a_status_filter_finds_runs_older_than_the_first_page", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator("[data-run]")).toHaveCount(50);
  await status(page).selectOption("failed");
  await expect(page.locator(row(fixture().runs.oldest))).toBeVisible();
  // The numbers are how many it finds.
  const n = await page.locator("[data-run]").count();
  await expect(howMany(page)).toHaveText(`${n} runs`);
  await expect(status(page).locator("option:checked")).toHaveText(`Failed (${n})`);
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
  await status(page).selectOption("cancelled");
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

test("filters_work_together_and_are_in_the_address", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/");
  await expect(page.getByRole("combobox", { name: "Version" })).toHaveCount(0);
  await page.getByRole("combobox", { name: "Pipeline" }).selectOption("wide");
  await expect(page.getByRole("combobox", { name: "Version" })).toBeVisible();
  await page.getByRole("combobox", { name: "Version" }).selectOption("1.0");
  await status(page).selectOption("failed");
  await expect(page).toHaveURL(/\?pipeline=wide&version=1\.0&status=failed$/);
  await expect(page.locator(row(fixture().runs.wide_failed))).toBeVisible();
  await expect(page.locator(row(fixture().runs.wide_ok))).toHaveCount(0);
  await expect(page.locator(row(fixture().runs.oldest))).toHaveCount(0);
  await expect(howMany(page)).toHaveText(/^\d+ runs?$/);
  // Whoever opens the address sees the same.
  const address = page.url();
  await page.goto("about:blank");
  await page.goto(address);
  await expect(page.locator(row(fixture().runs.wide_failed))).toBeVisible();
  await expect(page.locator(row(fixture().runs.wide_ok))).toHaveCount(0);
  await expect(status(page)).toHaveValue("failed");
  // One is taken off, and then all of them.
  await page.getByRole("button", { name: "Remove the filter Status: Failed" }).click();
  await expect(page.locator(row(fixture().runs.wide_ok))).toBeVisible();
  await expect(page.locator(row(fixture().runs.ok))).toHaveCount(0);
  await page.getByRole("button", { name: "Clear all" }).click();
  await expect(page.locator(row(fixture().runs.ok))).toBeVisible();
  await expect(page).toHaveURL(/\/$/);
  expect(errors).toEqual([]);
});

test("a_run_is_found_by_its_name_or_title", async ({ page }) => {
  await page.goto("/");
  const search = page.getByRole("searchbox", { name: "Search by name or title" });
  for (const text of ["fanout-draft-1", "batch 3"]) {
    await search.fill(text);
    await expect(page.getByRole("button", { name: `Remove the filter Search: ${text}` })).toBeVisible();
    await expect(page.locator(row(fixture().runs.fanout))).toBeVisible();
    await expect(page.locator(row(fixture().runs.ok))).toHaveCount(0);
  }
  await search.fill("no run is called this");
  await expect(page.getByText("No runs match these filters.")).toBeVisible();
  await expect(howMany(page)).toHaveText("0 runs");
  await page.getByRole("button", { name: "Clear all" }).click();
  await expect(search).toHaveValue("");
  await expect(page.locator(row(fixture().runs.ok))).toBeVisible();
});

test("what_is_typed_while_an_answer_is_on_its_way_is_kept", async ({ page }) => {
  await page.route("**/api/v1/runs?*search=*", async (route) => {
    await new Promise((r) => setTimeout(r, 700));
    await route.continue();
  });
  await page.goto("/");
  const search = page.getByRole("searchbox");
  await search.pressSequentially("fanout-draft-1", { delay: 120 });
  await expect(page).toHaveURL(/search=fanout-draft-1$/);
  await expect(search).toHaveValue("fanout-draft-1");
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("runs_are_narrowed_by_the_dates_they_started_where_the_reader_is", async ({ page }) => {
  const asked: URLSearchParams[] = [];
  page.on("request", (r) => {
    const at = new URL(r.url());
    if (at.pathname === "/api/v1/runs") asked.push(at.searchParams);
  });
  await page.goto("/");
  await expect(page.locator(row(fixture().runs.ok))).toBeVisible();
  const date = page.getByRole("combobox", { name: "Date" });
  await date.selectOption("today");
  const midnight = await page.evaluate(() => new Date().setHours(0, 0, 0, 0));
  await expect.poll(() => asked.at(-1)?.get("started_from")).toBe(String(midnight));
  await date.selectOption("between");
  await page.getByLabel("Started from").fill("2026-11-01");
  await page.getByLabel("Started until").fill("2026-11-30");
  await expect(page).toHaveURL(/\?from=2026-11-01&to=2026-11-30$/);
  // The last day counts too.
  const [from, until] = await page.evaluate(() => [new Date(2026, 10, 1).getTime(), new Date(2026, 11, 1).getTime()]);
  await expect.poll(() => asked.at(-1)?.get("started_until")).toBe(String(until));
  expect(asked.at(-1)?.get("started_from")).toBe(String(from));
  await expect(page.getByRole("button", { name: "Remove the filter Started until: 30 Nov 2026" })).toBeVisible();
  await page.getByRole("button", { name: "Clear all" }).click();
  await expect(page.getByLabel("Started from")).toHaveCount(0);
});

test("the_list_is_ordered_by_a_columns_header", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/");
  await expect(page.locator("[data-run]")).toHaveCount(50);
  const newest = await listed(page);
  const head = (name: string) => page.getByRole("columnheader", { name, exact: true });
  await expect(head("Started")).toHaveAttribute("aria-sort", "descending");
  await head("Took").getByRole("button").click();
  await expect(head("Took")).toHaveAttribute("aria-sort", "descending");
  await expect(page).toHaveURL(/\?order=longest$/);
  await expect.poll(() => listed(page)).not.toEqual(newest);
  await head("Started").getByRole("button").click();
  await head("Started").getByRole("button").click();
  await expect(head("Started")).toHaveAttribute("aria-sort", "ascending");
  await expect(page.locator("[data-run]").first()).toHaveAttribute("data-run", fixture().runs.oldest);
  expect(errors).toEqual([]);
});

test("a_run_is_started_from_the_list_by_choosing_its_pipeline", async ({ page }) => {
  await page.goto("/");
  await page.getByRole("button", { name: "New run" }).click();
  const which = page.locator('[data-field="which-pipeline"]');
  await expect(which.getByRole("link").first()).toBeFocused();
  // One that says what it does says so here.
  await expect(which.getByRole("link", { name: /^gated/ })).toContainText("Counts a text, if it is written in capitals.");
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(which).toHaveCount(0);
  await expect(page.getByRole("button", { name: "New run" })).toBeFocused();
  // From a project's page, the form has the project filled in.
  await page.goto("/projects/atlas");
  await page.getByRole("button", { name: "New run" }).click();
  await which.getByRole("link", { name: /^fanout/ }).click();
  await expect(page).toHaveURL(/\/pipelines\/fanout\/[^/]+\/start\?project=ATLAS$/);
  await expect(page.getByRole("heading", { level: 1 })).toContainText("fanout");
  // Past the samplesheet, the input and the review.
  const next = page.locator('[data-field="wizard-buttons"]').getByRole("button", { name: /^(Next|Check)/ });
  await next.click();
  await next.click();
  await expect(page.locator('[data-field="preview"]')).toContainText("3 rows");
  await next.click();
  await expect(page.locator("#launch-project")).toHaveValue("ATLAS");
});

test("the_runs_of_a_project_and_of_an_analysis_have_the_same_filters", async ({ page }) => {
  for (const path of ["/projects/atlas", "/analyses/1"]) {
    await page.goto(path);
    await expect(page.locator(row(fixture().runs.fanout))).toBeVisible();
    await expect(page.getByRole("combobox", { name: "Project" })).toHaveCount(0);
    await status(page).selectOption("lost");
    await expect(page.getByText("No runs match these filters.")).toBeVisible();
    await page.getByRole("button", { name: "Clear all" }).click();
    await expect(page.locator(row(fixture().runs.fanout))).toBeVisible();
    // Only its own.
    await expect(page.locator(row(fixture().runs.ok))).toHaveCount(0);
  }
});

test("clear_all_also_drops_a_search_still_being_typed", async ({ page }) => {
  await page.goto("/?status=succeeded");
  await expect(page.locator(row(fixture().runs.ok))).toBeVisible();
  const search = page.getByRole("searchbox", { name: "Search by name or title" });
  // The search waits for a pause in the typing: here "Clear all" comes first.
  await page.clock.install();
  await search.fill("no such run");
  await page.getByRole("button", { name: "Clear all" }).click();
  await expect(search).toHaveValue("");
  await page.clock.runFor(1_000);
  await expect(page).toHaveURL(/\/$/);
  await expect(page.locator(row(fixture().runs.failed))).toBeVisible();
});
