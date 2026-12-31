// The pipelines page and a version's graph of steps, over the fixture's
// catalogue: `fanout` 1.0 (the default) and 2.0, and `gated` 1.0.
import { expect, test, type Locator } from "@playwright/test";
import { fixture, noBrowserErrors, signIn } from "./fixture";

async function box(l: Locator) {
  const b = await l.boundingBox();
  if (!b) throw new Error("not drawn");
  return b;
}

test("the_pipelines_page_lists_every_pipeline_and_its_versions", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/");
  await page.getByRole("link", { name: "Pipelines" }).click();
  await expect(page).toHaveURL(/\/pipelines$/);
  const fanout = page.locator('[data-pipeline="fanout"]');
  await expect(fanout.locator('[data-version="1.0"]')).toContainText("default");
  await expect(fanout.locator('[data-version="2.0"]')).not.toContainText("default");
  // What a launch needs: the samplesheet and the prefix, which has a file
  // of its own in the pipeline.
  await expect(fanout.locator('[data-version="1.0"]')).toContainText("samplesheet");
  await expect(fanout.locator('[data-version="1.0"]')).toContainText("prefix");
  await expect(page.locator('[data-pipeline="gated"]')).toBeVisible();
  await fanout.locator('[data-version="2.0"]').getByRole("link", { name: "Graph of steps" }).click();
  await expect(page).toHaveURL(/\/pipelines\/fanout\/2\.0$/);
  await expect(page.locator('[data-node="steps.report"]')).toBeVisible();
  expect(errors).toEqual([]);
});

test("a_versions_page_draws_its_graph_of_steps", async ({ page }) => {
  const errors = noBrowserErrors(page);
  // Without a version: the default one.
  await page.goto("/pipelines/fanout");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("fanout 1.0");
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
  await page.locator('[data-node="steps.transform"]').click();
  await expect(details.getByRole("heading", { level: 2 })).toHaveText("transform");
  await expect(details).toContainText("Runs once per row of samples");
  await expect(details).toContainText("Variants chosen by row.mode");
  await expect(details).toContainText("Runs as a host process");
  await expect(details).toContainText("1 CPU, 1,024 MB");
  await expect(details.locator('[data-input="src"]')).toContainText("merge, each row");
  await expect(details.locator('[data-input="prefix"]')).toContainText("prefix");
  await expect(details).toContainText("out");
  // From the keyboard too.
  await page.locator('[data-node="steps.report"]').focus();
  await page.keyboard.press("Enter");
  await expect(details.getByRole("heading", { level: 2 })).toHaveText("report");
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
  const added = page.locator('[data-pipeline="greeting"] [data-version="1.0"]');
  await expect(added).toContainText("greeting-v1");
  await expect(added.getByRole("link", { name: "Start a run" })).toBeVisible();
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
  await expect(page.locator('[data-pipeline="greeting"] [data-version="9.9"]')).toHaveCount(0);
});

test("only_an_admin_sees_how_to_add_a_version", async ({ page }) => {
  await signIn(page, "/pipelines", "sam@example.com");
  await expect(page.locator('[data-pipeline="fanout"]')).toBeVisible();
  await expect(page.getByRole("button", { name: "Add a version" })).toHaveCount(0);
});

test("a_pipeline_says_what_a_run_needs_in_words", async ({ page }) => {
  await page.goto("/pipelines");
  const needs = page.locator('[data-field="needs"]');
  await expect(needs.filter({ hasText: "sample, reads" }).first()).toHaveText(
    "A run needs nothing from you. The pipeline has its own samplesheet (columns sample, reads, mode) and prefix, which you can replace.",
  );
  await expect(page.locator('[data-pipeline="gated"]').locator(needs)).toHaveText("A run needs data.");
  await expect(page.locator("main")).not.toContainText("--samplesheet");
});

test("a_pipeline_and_its_inputs_say_what_they_are", async ({ page }) => {
  const what = "Counts a text, if it is written in capitals.";
  await page.goto("/pipelines");
  await expect(page.locator('[data-pipeline="gated"]')).toContainText(what);
  // One without a description says nothing in its place.
  await expect(page.locator('[data-pipeline="fanout"]')).toBeVisible();
  await expect(page.locator('[data-pipeline="fanout"] [data-field="description"]')).toHaveCount(0);
  await page.goto("/pipelines/gated/1.0");
  await expect(page.locator('[data-field="description"]')).toHaveText(what);
  await page.getByRole("link", { name: "Start a run" }).click();
  await expect(page.locator('[data-field="pipeline-description"]')).toHaveText(what);
  await expect(page.locator('[data-option="data"]')).toContainText("The text to count.");
});
