// The list of pipelines and each one's page, over the fixture's
// catalogue: `fanout` 1.0 (the default) and 2.0, and `gated` 1.0.
import { expect, test, type Locator, type Page } from "@playwright/test";
import { fixture, noBrowserErrors, signIn } from "./fixture";

async function box(l: Locator) {
  const b = await l.boundingBox();
  if (!b) throw new Error("not drawn");
  return b;
}

/** The parts of a pipeline's page. */
const tab = (page: Page, name: string) => page.getByRole("navigation", { name: "Parts of this pipeline" }).getByRole("link", { name });

/** How many runs a pipeline's row counts. The row is there first, with "…". */
async function runsOf(row: Locator) {
  const count = row.locator('[data-field="runs"]');
  await expect(count).toHaveText(/^\d+$/);
  return Number(await count.textContent());
}

test("the_pipelines_page_has_one_row_for_each_pipeline", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/");
  await page.getByRole("link", { name: "Pipelines" }).click();
  await expect(page).toHaveURL(/\/pipelines$/);
  // Two versions, and one row, with the version that a new run uses.
  const fanout = page.locator('[data-pipeline="fanout"]');
  await expect(fanout).toHaveCount(1);
  await expect(fanout.locator('[data-field="default-version"]')).toHaveText("1.0");
  await expect(fanout).not.toContainText("2.0");
  // As many runs as its own list of them says.
  const runs = await runsOf(fanout);
  expect(runs).toBeGreaterThan(0);
  await expect(fanout.getByRole("link", { name: "New run" })).toHaveAttribute("href", "/pipelines/fanout/1.0/start");
  await fanout.getByRole("link", { name: "fanout", exact: true }).click();
  await expect(page).toHaveURL(/\/pipelines\/fanout\/1\.0$/);
  // The list, with its own counts, stays until the page has loaded.
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("fanout");
  await expect(page.locator('[data-field="runs"]')).toContainText(`${runs} in all`);
  await tab(page, "Runs").click();
  await expect(page.locator('[data-field="how-many"]')).toHaveText(`${runs} ${runs === 1 ? "run" : "runs"}`);
  expect(errors).toEqual([]);
});

test("each_pipeline_leads_to_the_list_of_its_runs", async ({ page }) => {
  await page.goto("/pipelines");
  const wide = page.locator('[data-pipeline="wide"]');
  const runs = await runsOf(wide);
  await wide.getByRole("link", { name: "View runs of wide" }).click();
  await expect(page).toHaveURL(/\/\?pipeline=wide$/);
  const filters = page.getByRole("search", { name: "Filter the runs" });
  await expect(filters.getByRole("button", { name: "Pipeline: wide" })).toBeVisible();
  await expect(page.locator("[data-run]")).toHaveCount(runs);
  // The list can be narrowed further, or widened to every pipeline.
  await filters.getByRole("button", { name: "Pipeline: wide" }).click();
  await filters.getByLabel(/^wide/).uncheck();
  await expect(page.locator(`[data-run="${fixture().runs.ok}"]`)).toBeVisible();
});

test("a_pipeline_that_never_ran_leads_to_a_list_that_says_so", async ({ page }) => {
  await page.goto("/pipelines");
  const gated = page.locator('[data-pipeline="gated"]');
  await expect(gated.locator('[data-field="last-run"]')).toHaveText("Never");
  await gated.getByRole("link", { name: "View runs of gated" }).click();
  await expect(page.getByRole("button", { name: "Pipeline: gated" })).toBeVisible();
  await expect(page.getByText("No runs match these filters.")).toBeVisible();
  await expect(page.locator("[data-run]")).toHaveCount(0);
});

test("a_pipelines_page_opens_on_what_a_run_needs_and_where_it_came_from", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0");
  const needs = page.locator('[data-field="needs"]');
  for (const [column, what] of [
    ["sample", "a name for the row"],
    ["reads", "a file"],
    ["mode", "lower or upper"],
  ] as const) {
    await expect(needs.locator('[data-need="samplesheet"] dl > div').filter({ hasText: column }).filter({ hasText: what })).toBeVisible();
  }
  await expect(needs.locator('[data-need="prefix"]')).toContainText("The pipeline has its own, which you can replace.");
  await expect(needs).not.toContainText("--");
  await expect(page.locator('[data-field="source"]')).toContainText("The folder /");
  await expect(page.locator('[data-field="added"]')).toContainText("by a person");
  await expect(page.locator('[data-field="steps"]')).toHaveText("5, of which 3 run once per row");
  await expect(page.locator('[data-field="images"]')).toHaveText("None: its steps run as host processes");
  await page.locator('[data-field="last-run"]').getByRole("link").click();
  await expect(page).toHaveURL(/\/runs\//);
  // One that must be given files says what they are.
  await page.goto("/pipelines/gated/1.0");
  await expect(needs.locator('[data-need="data"]')).toHaveText(/^The text to count\.\s*$/);
});

test("what_a_run_needs_names_only_files_that_the_server_takes", async ({ page }) => {
  // With logins, a run may not read the server's own disk.
  const reads = page.locator('[data-need="samplesheet"] dl > div').filter({ hasText: "reads" });
  await page.goto("/pipelines/fanout/1.0");
  await expect(reads).toContainText("its path, whole or from the samplesheet's folder, or its s3:// address");
  await signIn(page, "/pipelines/fanout/1.0", "priya@example.com");
  await expect(reads).toContainText("a file: its s3:// address, or its path from the samplesheet's folder");
});

test("runs_are_counted_for_each_version_and_the_last_one_is_dated", async ({ page }) => {
  const at = (day: number) => new Date(2026, 11, day, 12).getTime();
  const versions = [
    { version: "1.0", runs: 3, last_ms: at(20) },
    { version: "draft", runs: 1, last_ms: at(24) },
  ];
  await page.route("**/api/v1/runs/choices*", (route) => route.fulfill({ json: { started_by: [], pipelines: [{ name: "fanout", versions }] } }));
  await page.goto("/pipelines");
  await expect(page.locator('[data-pipeline="fanout"] [data-field="last-run"]')).toContainText("24 Dec 2026");
  await expect(page.locator('[data-pipeline="fanout"] [data-field="runs"]')).toHaveText("4");
  await expect(page.locator('[data-pipeline="gated"] [data-field="last-run"]')).toHaveText("Never");
  await page.goto("/pipelines/fanout/1.0?tab=versions");
  await expect(page.locator('[data-version="1.0"] [data-field="runs"]')).toHaveText("3");
  await expect(page.locator('[data-version="2.0"] [data-field="runs"]')).toHaveText("0");
});

test("a_retired_version_starts_no_run", async ({ page }) => {
  await page.route("**/api/v1/pipelines/fanout/2.0", async (route) => {
    const answer = await route.fetch();
    await route.fulfill({ response: answer, json: { ...(await answer.json()), retired: true } });
  });
  await page.goto("/pipelines/fanout/1.0");
  await expect(page.getByRole("link", { name: "New run" })).toBeVisible();
  await page.goto("/pipelines/fanout/2.0");
  await expect(page.getByText("retired: no new run can use it")).toBeVisible();
  // Nothing on the page shows that it knows what this server allows.
  await page.waitForLoadState("networkidle");
  await expect(page.getByRole("link", { name: "New run" })).toHaveCount(0);
});

test("each_part_of_a_pipelines_page_has_its_own_address", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/pipelines/fanout/1.0");
  await expect(tab(page, "Overview")).toHaveAttribute("aria-current", "page");
  await tab(page, "Versions").click();
  await expect(page).toHaveURL(/\?tab=versions$/);
  await expect(page.locator('[data-field="graph"]')).toHaveCount(0);
  const two = page.locator('[data-version="2.0"]');
  await expect(page.locator("[data-version]").first()).toHaveAttribute("data-version", "2.0");
  await expect(page.locator('[data-version="1.0"]')).toContainText("default");
  await expect(two).not.toContainText("default");
  await expect(two).toContainText("The folder /");
  await expect(two.locator('[data-field="runs"]')).toHaveText(/^\d+$/);
  await page.goBack();
  await expect(page.locator('[data-field="graph"]')).toBeVisible();
  // Another version, on the same part of the page.
  await page.goto("/pipelines/fanout/1.0?tab=images");
  await expect(page.locator('[data-image-of="merge"]')).toContainText("Runs as a host process");
  await page.getByLabel("Version", { exact: true }).selectOption({ label: "2.0" });
  await expect(page).toHaveURL(/\/pipelines\/fanout\/2\.0\?tab=images$/);
  await expect(page.getByRole("heading", { name: "Images of 2.0" })).toBeVisible();
  expect(errors).toEqual([]);
});

test("a_pipelines_runs_are_only_its_own_and_can_be_narrowed", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0?tab=runs");
  await expect(page.locator("[data-run]").first()).toBeVisible();
  await expect(page.getByLabel("Pipeline", { exact: true })).toHaveCount(0);
  const names = await page.locator('[data-run] [data-field="number"]').allTextContents();
  expect(names.filter((n) => !n.startsWith("FANOUT"))).toEqual([]);
  // The list's own version filter, and not the page's version. It offers the
  // versions that have runs: the fixture's own run is of a draft.
  const filters = page.getByRole("search", { name: "Filter the runs" });
  await filters.getByRole("button", { name: /^Version/ }).click();
  await filters.getByLabel(/^draft/).check();
  await expect(page).toHaveURL(/tab=runs&version=draft$/);
  await expect(filters.getByRole("button", { name: /^Version: draft/ })).toBeVisible();
  await expect(page.locator('[data-run] [data-field="pipeline"]').first()).toHaveText("draft");
  // Taking every filter off leaves the pipeline's runs.
  await filters.getByRole("button", { name: /^Status/ }).click();
  await filters.getByLabel(/^Failed/).check();
  await page.getByRole("button", { name: "Clear all" }).click();
  await expect(page).toHaveURL(/\?tab=runs$/);
  await expect(page.locator('[data-field="number"]').first()).toContainText("FANOUT");
});

test("a_versions_page_draws_its_graph_of_steps", async ({ page }) => {
  const errors = noBrowserErrors(page);
  // Without a version: the default one.
  await page.goto("/pipelines/fanout");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("fanout");
  await expect(page.getByLabel("Version", { exact: true })).toHaveValue("1.0");
  const node = (id: string) => page.locator(`[data-node="${id}"]`);
  // Steps run once per row are drawn as stacks.
  await expect(node("steps.merge")).toHaveAttribute("data-stack", "true");
  await expect(node("steps.report")).toHaveAttribute("data-stack", "false");
  // Each arrow says how the step reads what it comes from.
  await expect(page.locator('[data-edge="steps.merge->steps.transform"]')).toContainText("each row");
  await expect(page.locator('[data-edge="steps.count->steps.report"]')).toContainText("all rows");
  // (A straight vertical arrow has no width, so check it is there, not "visible".)
  await expect(page.locator('[data-edge="tables.samples->steps.merge"]')).toHaveAttribute("data-kind", "rows");
  // Everything flows down the page: inputs on top, the report last.
  const top = (await box(node("inputs.prefix"))).y;
  expect((await box(node("steps.prefix"))).y).toBeGreaterThan(top);
  expect((await box(node("steps.transform"))).y).toBeGreaterThan((await box(node("steps.merge"))).y);
  expect((await box(node("steps.count"))).y).toBeGreaterThan((await box(node("steps.transform"))).y);
  expect((await box(node("steps.report"))).y).toBeGreaterThan((await box(node("steps.count"))).y);
  expect(errors).toEqual([]);
});

test("a_step_that_takes_the_whole_samplesheet_says_so", async ({ page }) => {
  await page.goto("/pipelines/fanout/2.0");
  await expect(page.locator('[data-edge="tables.samples->steps.report"]')).toContainText("whole table");
  await page.locator('[data-node="steps.report"]').click();
  await expect(page.locator('[data-input="sheet"]')).toHaveText("sheet from the whole table samples");
});

test("a_decision_gate_is_drawn_as_only_if", async ({ page }) => {
  await page.goto("/pipelines/gated/1.0");
  await expect(page.locator('[data-edge="steps.choose->steps.big"]')).toContainText("only if upper");
  await expect(page.locator('[data-node="steps.choose"]')).toContainText("decision");
});

test("the_steps_are_listed_in_order_with_what_they_run_after", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0");
  const items = page.locator("[data-step-item]");
  // Read the order only once the list is drawn.
  await expect(items).toHaveCount(5);
  const order = await items.evaluateAll((li) => li.map((l) => l.getAttribute("data-step-item")));
  for (const [before, after] of [
    ["merge", "transform"],
    ["prefix", "transform"],
    ["transform", "count"],
    ["count", "report"],
  ] as const) {
    expect(order.indexOf(before), `${before} before ${after}`).toBeLessThan(order.indexOf(after));
  }
  await expect(page.locator('[data-step-item="transform"]')).toContainText("after merge (each row), prefix");
  await expect(page.locator('[data-step-item="report"]')).toContainText("after count (all rows)");
  await expect(page.locator('[data-step-item="merge"]')).toContainText("once per row of samples");
});

test("choosing_a_step_shows_its_container_resources_and_inputs", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0");
  const details = page.locator('[data-field="step-details"]');
  // The first step is chosen already.
  await expect(details.getByRole("heading", { level: 3 })).toHaveText("merge");
  await page.locator('[data-node="steps.transform"]').click();
  await expect(details.getByRole("heading", { level: 3 })).toHaveText("transform");
  await expect(details).toContainText("Runs once per row of samples");
  await expect(details).toContainText("Variants chosen by row.mode");
  await expect(details).toContainText("it runs as a host process");
  await expect(details).toContainText("1 CPU, 1,024 MB");
  await expect(details.locator('[data-input="src"]')).toContainText("merge, each row");
  await expect(details.locator('[data-input="prefix"]')).toContainText("prefix");
  await expect(details).toContainText("out");
  // Beside the graph, and as high.
  const [graph, side] = [await box(page.locator('[data-field="graph"]')), await box(details)];
  expect(side.x).toBeGreaterThanOrEqual(graph.x + graph.width - 1);
  expect(Math.abs(side.y - graph.y)).toBeLessThanOrEqual(1);
  // What it runs, for each of its variants.
  await expect(details.locator('[data-field="command"]').first()).toBeHidden();
  await details.getByText("Show").click();
  await expect(details.locator('[data-field="command"]').filter({ hasText: "upper" }).first()).toBeVisible();
  // From the keyboard too, in a list that shows itself there.
  const report = page.locator('[data-step-item="report"]').getByRole("button");
  await report.focus();
  await expect.poll(async () => (await box(report)).height).toBeGreaterThan(10);
  await page.keyboard.press("Enter");
  await expect(details.getByRole("heading", { level: 3 })).toHaveText("report");
  await expect(details.locator('[data-input="counts"]')).toContainText("count, all rows");
});

test("an_unknown_pipeline_says_so", async ({ page }) => {
  await page.goto("/pipelines/nope/1.0");
  await expect(page.locator('[data-field="not-found"]')).toContainText("nope 1.0");
});

test("an_admin_adds_a_pipeline_version_from_git_on_the_pipelines_page", async ({ page }) => {
  await signIn(page, "/pipelines", "priya@example.com");
  const errors = noBrowserErrors(page);
  // The pipelines come first; the form opens when it is asked for.
  await expect(page.locator('[data-pipeline="fanout"]')).toBeVisible();
  const form = page.locator('[data-field="add-version"]');
  await expect(form).toHaveCount(0);
  await page.getByRole("button", { name: "Add a version" }).click();
  await form.getByLabel("Pipeline").fill("greeting");
  await form.getByLabel("Version").fill("1.0");
  await form.getByLabel("From git").fill(fixture().git_source);
  await form.getByRole("button", { name: "Add" }).click();
  await expect(page.locator('[data-field="version-added"]')).toContainText("Added greeting 1.0");
  await expect(form).toHaveCount(0);
  // Listed at once, ready to launch.
  const added = page.locator('[data-pipeline="greeting"]');
  await expect(added.locator('[data-field="default-version"]')).toHaveText("1.0");
  await expect(added.getByRole("link", { name: "New run" })).toBeVisible();
  // Its page says who added it, and from where.
  await added.getByRole("link", { name: "greeting", exact: true }).click();
  await expect(page.locator('[data-field="added"]')).toContainText("by Priya");
  await expect(page.locator('[data-field="source"]')).toContainText("greeting-v1");
  expect(errors).toEqual([]);
});

test("a_version_that_cannot_be_fetched_says_why", async ({ page }) => {
  await signIn(page, "/pipelines", "priya@example.com");
  const form = page.locator('[data-field="add-version"]');
  await page.getByRole("button", { name: "Add a version" }).click();
  await form.getByLabel("Pipeline").fill("greeting");
  await form.getByLabel("Version").fill("9.9");
  await form.getByLabel("From git").fill(fixture().git_source.replace("greeting-v1", "no-such-tag"));
  await form.getByRole("button", { name: "Add" }).click();
  await expect(form.getByRole("alert")).toContainText("no-such-tag");
  await expect(page.locator('[data-field="default-version"]').filter({ hasText: "9.9" })).toHaveCount(0);
});

test("only_an_admin_sees_how_to_add_a_version", async ({ page }) => {
  await signIn(page, "/pipelines", "sam@example.com");
  await expect(page.locator('[data-pipeline="fanout"]')).toBeVisible();
  await expect(page.getByRole("button", { name: "Add a version" })).toHaveCount(0);
});

test("a_pipeline_and_its_inputs_say_what_they_are", async ({ page }) => {
  const what = "Counts a text, if it is written in capitals.";
  await page.goto("/pipelines");
  await expect(page.locator('[data-pipeline="gated"]')).toContainText(what);
  await expect(page.locator('[data-pipeline="fanout"] [data-field="description"]')).toHaveText("No description");
  await page.goto("/pipelines/gated/1.0");
  await expect(page.locator('[data-field="description"]')).toHaveText(what);
  await page.getByRole("link", { name: "New run" }).click();
  await expect(page.locator('[data-field="pipeline-description"]')).toHaveText(what);
  await expect(page.locator('[data-option="data"]')).toContainText("The text to count.");
});

test("on_a_phone_the_steps_are_a_list_and_not_a_graph", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 800 });
  await page.goto("/pipelines/fanout/1.0");
  await expect(page.locator("[data-step-item]")).toHaveCount(5);
  await expect(page.locator('[data-field="graph"]')).toBeHidden();
  await page.locator('[data-step-item="count"]').getByRole("button").click();
  await expect(page.locator('[data-field="step-details"]').getByRole("heading", { level: 3 })).toHaveText("count");
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
});
