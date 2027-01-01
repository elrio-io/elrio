// The runs list (ARCHITECTURE.md §15): one row per run with its
// pipeline and version, status, how far it got, who started it, when and
// how long it took; search, filters and order, kept in the address; a
// running run's row updates; and New run.
import { expect, test, type Page } from "@playwright/test";
import { fixture, noBrowserErrors, runAt, startRun } from "./fixture";

/** The button of a filter, whatever is chosen in it. */
const filter = (page: Page, name: string) => page.getByRole("search").getByRole("button", { name: new RegExp(`^${name}\\b(?! by)`) });
/** Ticks, or takes the tick off, choices of a filter, and closes it. */
async function pick(page: Page, name: string, ...choices: string[]) {
  await filter(page, name).click();
  const list = page.getByRole("group", { name, exact: true });
  for (const c of choices) await list.locator("label").filter({ hasText: new RegExp(`^${c}`) }).click();
  await page.keyboard.press("Escape");
  await expect(list).toHaveCount(0);
}
/** How many runs a choice says that it gives. */
async function gives(page: Page, name: string, choice: string): Promise<number> {
  await filter(page, name).click();
  const said = await page.getByRole("group", { name, exact: true }).locator("label").filter({ hasText: new RegExp(`^${choice}`) }).innerText();
  await page.keyboard.press("Escape");
  return Number(/(\d+)\s*rows?/.exec(said)?.[1]);
}
const next = (page: Page) => page.getByRole("button", { name: "Next", exact: true });
const tick = (page: Page, run: string) => page.locator(row(run)).getByRole("checkbox");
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
  await pick(page, "Status", "Failed");
  await expect(page.locator(row(fixture().runs.wide_failed))).toBeVisible();
  await expect(page.locator(row(fixture().runs.ok))).toHaveCount(0);
  const states = await page.locator('[data-run] [data-field="state"]').allInnerTexts();
  expect(new Set(states)).toEqual(new Set(["Failed"]));
  await pick(page, "Status", "Failed");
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
  await expect(page.locator('[data-field="shown"]')).toHaveText(`1 to 50 of ${every.length}`);
  await expect(page.getByRole("button", { name: "Previous" })).toBeDisabled();
  const ids = await listed(page);
  while (await next(page).isEnabled()) {
    const first = (await listed(page))[0];
    await next(page).click();
    await expect(page.locator("[data-run]").first()).not.toHaveAttribute("data-run", first ?? "");
    ids.push(...(await listed(page)));
  }
  // Every run once, in the server's order.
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
    const states = q.getAll("state");
    const ids = q.getAll("run");
    const at = all().filter((r) => (!states.length || states.includes(r.state)) && (!ids.length || ids.includes(r.run_id)));
    const skip = Number(q.get("skip") ?? 0);
    await route.fulfill({ json: at.slice(skip, skip + Number(q.get("limit") ?? 50)) });
  });
  await page.route("**/api/v1/runs/counts*", (route) => {
    const of = (state: string) => all().filter((r) => r.state === state).length;
    const [running, succeeded, failed, cancelled, interrupted, lost] = ["running", "succeeded", "failed", "cancelled", "interrupted", "lost"].map(of);
    return route.fulfill({ json: { total: all().length, running, succeeded, failed, cancelled, interrupted, lost, sign_offs: {}, projects: {}, pipelines: {}, versions: {}, started_by: {} } });
  });
}
const listed = (page: Page) => page.locator("[data-run]").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-run")));

test("the_second_page_keeps_up_as_runs_start_and_end", async ({ page }) => {
  let all = many(120, (n) => (n === 65 ? "running" : "succeeded"));
  await answerFrom(page, () => all);
  await page.goto("/");
  await expect(page.locator("[data-run]")).toHaveCount(50);
  await next(page).click();
  await expect(page).toHaveURL(/\?page=2$/);
  await expect(page.locator(`${row("run-65")} [data-field="state"]`)).toHaveText("Running");
  // Two more start, one ends, and one gets a verdict.
  all = [
    made(122),
    made(121),
    ...all.map((r) => (r.run_id === "run-65" ? made(65) : r.run_id === "run-60" ? { ...r, verdict: { verdict: { type: "rejected", reason: "swapped" }, by: null, ts_ms: 1 } } : r)),
  ];
  await expect(page.locator(`${row("run-65")} [data-field="state"]`)).toHaveText("Succeeded", { timeout: 15_000 });
  await expect(page.locator(row("run-60"))).toContainText("Rejected");
  await expect.poll(() => listed(page), { timeout: 15_000 }).toEqual(all.slice(50, 100).map((r) => r.run_id));
});

test("a_page_that_is_no_longer_there_gives_the_last_one", async ({ page }) => {
  let all = many(60, () => "running");
  await answerFrom(page, () => all);
  await page.goto("/?status=running&page=2");
  await expect(page.locator("[data-run]")).toHaveCount(10);
  // The oldest 20 end, so there is only one page of running ones.
  all = many(60, (n) => (n > 20 ? "running" : "succeeded"));
  await expect(page.locator("[data-run]")).toHaveCount(40, { timeout: 15_000 });
  await expect(page).toHaveURL(/\?status=running$/);
  await page.goto("/?page=99");
  await expect(page.locator("[data-run]")).toHaveCount(10);
});

test("the_number_of_rows_on_a_page_can_be_chosen", async ({ page }) => {
  await answerFrom(page, () => many(120));
  await page.goto("/?page=2");
  await expect(page.locator("[data-run]").first()).toHaveAttribute("data-run", "run-70");
  await page.getByRole("combobox", { name: "Rows on a page" }).selectOption("100");
  await expect(page.locator("[data-run]")).toHaveCount(100);
  await expect(page.locator("[data-run]").first()).toHaveAttribute("data-run", "run-120");
  await expect(page).toHaveURL(/\?rows=100$/);
});

test("the_headings_and_the_pages_stay_in_view_while_the_rows_scroll", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await answerFrom(page, () => many(60));
  await page.goto("/");
  await page.locator(row("run-11")).scrollIntoViewIfNeeded();
  await expect(page.locator(row("run-60"))).not.toBeInViewport();
  await expect(page.getByRole("columnheader", { name: "Took" })).toBeInViewport();
  await expect(next(page)).toBeInViewport();
});

test("a_status_filter_finds_runs_older_than_the_first_page", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator("[data-run]")).toHaveCount(50);
  await pick(page, "Status", "Failed");
  await expect(page.locator(row(fixture().runs.oldest))).toBeVisible();
  // The numbers are how many it finds.
  const n = await page.locator("[data-run]").count();
  await expect(howMany(page)).toHaveText(`${n} runs`);
  expect(await gives(page, "Status", "Failed")).toBe(n);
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
  await pick(page, "Status", "Cancelled");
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
  // A fixed day, because the tests' own runs can be from last year at New Year.
  const started_ms = new Date(2025, 11, 31, 23, 59).getTime();
  await page.route("**/api/v1/runs?*", async (route) => {
    const response = await route.fetch();
    const got = (await response.json()) as { run_id: string }[];
    await route.fulfill({ response, json: got.map((r) => (r.run_id === fixture().runs.wide_ok ? { ...r, title, number: "EXPRESSION-DRAFT-13", started_ms, ended_ms: started_ms + 67_000 } : r)) });
  });
  await page.goto("/");
  const wide = page.locator(row(fixture().runs.wide_ok));
  await expect(wide.locator('[data-field="title"]')).toHaveText(title);
  const cut = await wide.locator('[data-field="title"]').evaluate((el) => el.scrollWidth > el.clientWidth + 1 || el.scrollHeight > el.clientHeight + 1);
  expect(cut).toBe(false);
  // The date is on one line, and so is the name.
  const heights = await wide.locator('[data-field="started"]').evaluate((el) => el.getClientRects().length);
  expect(heights).toBe(1);
  const lines = await wide.locator('[data-field="number"]').evaluate((el) => el.getClientRects().length);
  expect(lines).toBe(1);
  await expect(wide.locator('[data-field="started"]')).toHaveText("31 Dec 2025, 23:59");
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("filters_work_together_and_are_in_the_address", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/");
  await expect(filter(page, "Version")).toHaveCount(0);
  await pick(page, "Pipeline", "wide");
  await pick(page, "Version", "1\\.0");
  await pick(page, "Status", "Failed");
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
  await expect(filter(page, "Status")).toHaveText(/^Status: Failed/);
  // One is taken off, and then all of them.
  await pick(page, "Status", "Failed");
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
  await pick(page, "Started", "Today");
  const midnight = await page.evaluate(() => new Date().setHours(0, 0, 0, 0));
  await expect.poll(() => asked.at(-1)?.get("started_from")).toBe(String(midnight));
  await expect(filter(page, "Started")).toHaveText(/^Started: Today/);
  await filter(page, "Started").click();
  await page.getByLabel("Between two dates").check();
  await page.getByLabel("Started from").fill("2026-11-01");
  await page.getByLabel("Started until").fill("2026-11-30");
  await expect(page).toHaveURL(/\?from=2026-11-01&to=2026-11-30$/);
  // The last day counts too.
  const [from, until] = await page.evaluate(() => [new Date(2026, 10, 1).getTime(), new Date(2026, 11, 1).getTime()]);
  await expect.poll(() => asked.at(-1)?.get("started_until")).toBe(String(until));
  expect(asked.at(-1)?.get("started_from")).toBe(String(from));
  await expect(filter(page, "Started")).toHaveText(/^Started: 1 Nov 2026 to 30 Nov 2026/);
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
  await expect(page).toHaveURL(/\?order=-took$/);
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
    await expect(filter(page, "Project")).toHaveCount(0);
    await pick(page, "Status", "Lost");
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

test("a_filter_takes_several_values_and_says_how_many_runs_each_gives", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/");
  const failed = await gives(page, "Status", "Failed");
  const lost = await gives(page, "Status", "Lost");
  expect(failed).toBeGreaterThan(1);
  expect(lost).toBeGreaterThan(0);
  await pick(page, "Status", "Failed", "Lost");
  await expect(page).toHaveURL(/\?status=failed&status=lost$/);
  await expect(howMany(page)).toHaveText(`${failed + lost} runs`);
  await expect(filter(page, "Status")).toHaveText(/^Status: Failed, Lost/);
  expect(new Set(await page.locator('[data-run] [data-field="state"]').allInnerTexts())).toEqual(new Set(["Failed", "Lost"]));
  // Another filter counts only the runs that this one leaves, and this one
  // still counts what each of its choices would give.
  const wide = await gives(page, "Pipeline", "wide");
  await pick(page, "Pipeline", "wide");
  await expect(howMany(page)).toHaveText(`${wide} ${wide === 1 ? "run" : "runs"}`);
  await expect.poll(() => gives(page, "Status", "Succeeded")).toBeGreaterThan(0);
  expect(errors).toEqual([]);
});

test("the_link_to_one_pipelines_runs_narrows_the_list_to_them", async ({ page }) => {
  await page.goto("/?pipeline=wide");
  await expect(page.locator(row(fixture().runs.wide_ok))).toBeVisible();
  await expect(page.locator(row(fixture().runs.ok))).toHaveCount(0);
  await expect(filter(page, "Pipeline")).toHaveText(/^Pipeline: wide/);
});

test("columns_are_chosen_and_the_browser_remembers_them", async ({ page }) => {
  await page.goto("/");
  const head = (name: string) => page.getByRole("columnheader", { name, exact: true });
  await expect(head("Started by")).toBeVisible();
  await expect(head("Ended")).toHaveCount(0);
  await page.getByRole("button", { name: "Columns" }).click();
  await page.getByLabel("Ended").check();
  await page.getByLabel("Tasks").check();
  await page.getByLabel("Started by", { exact: true }).uncheck();
  await expect(head("Ended")).toBeVisible();
  await expect(head("Started by")).toHaveCount(0);
  await expect(page.locator(`${row(fixture().runs.wide_ok)} [data-field="tasks"]`)).toHaveText("193 of 193 tasks");
  await page.reload();
  await expect(head("Ended")).toBeVisible();
  await expect(head("Started by")).toHaveCount(0);
  await page.getByRole("button", { name: "Columns" }).click();
  await page.getByRole("button", { name: "Back to the usual columns" }).click();
  await expect(head("Ended")).toHaveCount(0);
  await expect(head("Started by")).toBeVisible();
});

test("two_ticked_runs_are_compared_the_older_one_first", async ({ page }) => {
  await page.goto("/");
  const compare = page.getByRole("group", { name: "The ticked runs" });
  await expect(compare).toHaveCount(0);
  await tick(page, fixture().runs.wide_failed).check();
  await expect(compare.getByRole("button", { name: "Compare" })).toBeDisabled();
  await tick(page, fixture().runs.wide_ok).check();
  await expect(compare).toContainText("2 ticked");
  await compare.getByRole("link", { name: "Compare" }).click();
  await expect(page).toHaveURL(new RegExp(`/runs/${runAt("wide_ok")}/compare/`));
  await expect(page.getByRole("heading", { level: 1 })).toContainText("WIDE-1");
});

test("ticks_last_over_pages_and_end_with_another_filter", async ({ page }) => {
  await answerFrom(page, () => many(60));
  await page.goto("/");
  await tick(page, "run-60").check();
  await next(page).click();
  await expect(page.locator("[data-run]")).toHaveCount(10);
  await page.getByRole("checkbox", { name: "Tick every row on this page" }).check();
  await expect(page.getByText("11 ticked")).toBeVisible();
  await page.getByRole("button", { name: "Previous" }).click();
  await expect(tick(page, "run-60")).toBeChecked();
  await expect(tick(page, "run-59")).not.toBeChecked();
  // A ticked run that a filter hides could be moved by mistake.
  await pick(page, "Status", "Succeeded");
  await expect(page.getByText(/ticked/)).toHaveCount(0);
  await expect(tick(page, "run-60")).not.toBeChecked();
});

const projectOf = async (run: string) => ((await (await fetch(`${fixture().url}/api/v1/runs/${run}`)).json()) as { project?: string | null }).project ?? null;
/** Moves a run as someone else would, on another page. */
async function moveElsewhere(run: string, project?: string) {
  const res = await fetch(`${fixture().url}/api/v1/runs/${run}/project`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ project, by: { type: "web_page" } }),
  });
  expect(res.ok).toBe(true);
}
/** A new run that is over. */
async function ended(): Promise<string> {
  const { run, done, release } = await startRun("held");
  release();
  await done;
  return run;
}
async function moveTicked(page: Page, to: string) {
  await page.getByRole("button", { name: "Move to a project" }).click();
  await page.getByRole("list", { name: "Projects" }).getByRole("button", { name: to }).click();
}

test("a_ticked_run_is_moved_from_where_it_is_now_not_from_where_it_was", async ({ page }) => {
  test.setTimeout(90_000);
  const run = await ended();
  await moveElsewhere(run, "ATLAS");
  await page.goto("/");
  await tick(page, run).check();
  await next(page).click();
  await expect(page.locator(row(run))).toHaveCount(0);
  await expect(page.getByText("1 ticked")).toBeVisible();
  await moveElsewhere(run);
  await moveTicked(page, "Tumour atlas");
  await expect(page.getByText("Moved 1 run to Tumour atlas.")).toBeVisible();
  expect(await projectOf(run)).toBe("ATLAS");
  // Nor does Undo take back what someone else did since.
  await moveElsewhere(run);
  await page.getByRole("button", { name: "Undo" }).click();
  await expect(page.getByText(/stayed: someone has moved it since\.$/)).toBeVisible();
  expect(await projectOf(run)).toBeNull();
});

test("a_ticked_run_that_leaves_the_list_is_unticked", async ({ page }) => {
  let all = many(120, () => "running");
  await answerFrom(page, () => all);
  await page.goto("/?status=running");
  await tick(page, "run-120").check();
  await tick(page, "run-119").check();
  await next(page).click();
  await tick(page, "run-70").check();
  await expect(page.getByText("3 ticked")).toBeVisible();
  // One ends on this page and one on the first; run-119 is still running.
  all = all.map((r) => (r.run_id === "run-120" || r.run_id === "run-70" ? made(Number(r.run_id.slice(4))) : r));
  await expect(page.getByText("1 ticked")).toBeVisible({ timeout: 15_000 });
  await page.getByRole("button", { name: "Previous" }).click();
  await expect(tick(page, "run-119")).toBeChecked();
});

test("a_run_that_left_the_list_a_moment_ago_is_not_moved", async ({ page }) => {
  let all = many(3, () => "running");
  await answerFrom(page, () => all);
  const asked: string[] = [];
  await page.route("**/api/v1/runs/*/project", (route) => {
    asked.push(route.request().url());
    return route.fulfill({ json: {} });
  });
  await page.goto("/?status=running");
  await tick(page, "run-3").check();
  await page.getByRole("button", { name: "Move to a project" }).click();
  all = many(3);
  // Before the page has asked again.
  await page.getByRole("list", { name: "Projects" }).getByRole("button", { name: "Tumour atlas" }).click();
  await expect(page.getByText("TOY-3 stayed: this list no longer has it.")).toBeVisible();
  expect(asked).toEqual([]);
});

test("the_list_of_projects_stays_on_the_screen_of_a_tablet", async ({ page }) => {
  await page.setViewportSize({ width: 780, height: 1000 });
  await page.goto("/");
  await tick(page, fixture().runs.wide_ok).check();
  await page.getByRole("button", { name: "Move to a project" }).click();
  const list = await page.getByRole("list", { name: "Projects" }).boundingBox();
  expect((list?.x ?? 0) + (list?.width ?? 999)).toBeLessThanOrEqual(780);
});

test("ticked_runs_move_to_a_project_and_back", async ({ page }) => {
  test.setTimeout(90_000);
  // Its own runs, because moving one is kept in its history for good.
  const [a, b] = [await ended(), await ended()];
  const filed = fixture().runs.fanout;
  expect([await projectOf(a), await projectOf(b), await projectOf(filed)]).toEqual([null, null, "ATLAS"]);
  await page.goto("/");
  await tick(page, a).check();
  await tick(page, b).check();
  await page.getByRole("button", { name: "Move to a project" }).click();
  await page.getByRole("list", { name: "Projects" }).getByRole("button", { name: "Tumour atlas" }).click();
  await expect(page.getByText("Moved 2 runs to Tumour atlas.")).toBeVisible();
  await expect(page.locator(`${row(a)} [data-field="project"]`)).toHaveText("Tumour atlas");
  expect([await projectOf(a), await projectOf(b)]).toEqual(["ATLAS", "ATLAS"]);
  await page.getByRole("button", { name: "Undo" }).click();
  await expect(page.getByText("Moved back.")).toBeVisible();
  expect([await projectOf(a), await projectOf(b)]).toEqual([null, null]);
  // One in an analysis stays, and the page says why.
  await tick(page, filed).check();
  await page.getByRole("button", { name: "Move to a project" }).click();
  await page.getByRole("button", { name: "No project" }).click();
  await expect(page.getByText("FANOUT-DRAFT-1 stayed: a run in an analysis is in the analysis's project, so move the analysis.")).toBeVisible();
  expect(await projectOf(filed)).toBe("ATLAS");
});

test("on_a_phone_each_run_is_a_block_and_the_order_is_chosen_from_a_list", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/");
  await expect(page.getByRole("columnheader", { name: "Took" })).toBeHidden();
  const first = page.locator("[data-run]").first();
  await expect(first.getByText("Started by")).toBeVisible();
  await page.getByRole("combobox", { name: "Order", exact: true }).selectOption("Oldest first");
  await expect(first).toHaveAttribute("data-run", fixture().runs.oldest);
  await expect(page).toHaveURL(/\?order=started$/);
  await pick(page, "Status", "Succeeded");
  await expect(filter(page, "Status")).toHaveText(/^Status: Succeeded/);
  await expect(first.locator('[data-field="state"]')).toHaveText("Succeeded");
  await tick(page, (await first.getAttribute("data-run")) ?? "").check();
  await page.getByRole("button", { name: "Move to a project" }).click();
  const list = await page.getByRole("list", { name: "Projects" }).boundingBox();
  expect(list?.x).toBeGreaterThanOrEqual(0);
  expect((list?.x ?? 0) + (list?.width ?? 999)).toBeLessThanOrEqual(390);
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
});
