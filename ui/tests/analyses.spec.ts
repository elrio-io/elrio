// Analyses on the pages (ARCHITECTURE.md §18).
import { expect, test } from "@playwright/test";
import { editDetails, fixture, noBrowserErrors, openStep, runAt, runMenu, signIn, startRun } from "./fixture";

test("the_analyses_page_lists_each_analysis_and_its_runs", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/analyses");
  const first = page.locator('[data-analysis="1"]');
  await expect(first).toContainText("Batch 3 quantification");
  await expect(first).toContainText("Tumour atlas");
  await first.getByRole("link", { name: "Batch 3 quantification" }).click();
  await expect(page).toHaveURL(/\/analyses\/1$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Batch 3 quantification");
  // Its runs, with their pipeline.
  const run = page.locator(`[data-run="${fixture().runs.fanout}"]`);
  await expect(run).toContainText("FANOUT-DRAFT-1");
  await expect(run).toContainText("fanout");
  await run.getByRole("link", { name: "FANOUT-DRAFT-1" }).click();
  await expect(page).toHaveURL(/\/runs\/fanout-draft-1$/);
  await expect(page.locator('[data-field="run-analysis"]')).toHaveText("Batch 3 quantification");
  expect(errors).toEqual([]);
});

test("a_projects_analyses_are_on_its_page_and_one_is_added_there", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/projects/atlas");
  await page.getByRole("navigation", { name: "Parts of this project" }).getByRole("link", { name: "Analyses" }).click();
  await expect(page).toHaveURL(/\/projects\/atlas\?tab=analyses$/);
  const first = page.locator('[data-analysis="1"]');
  await expect(first.locator('[data-field="accepted"]')).toHaveText("None yet");
  await expect(first.locator('[data-field="last-run"]')).toHaveText(/^\d+ \w+ \d{4}, \d\d:\d\d$/);
  // One added here goes in this project, without asking which.
  await page.getByRole("button", { name: "Add an analysis" }).click();
  await expect(page.getByLabel("Project", { exact: true })).toHaveCount(0);
  await page.getByLabel("Name").fill("Which trimmer");
  await page.getByRole("button", { name: "Add the analysis" }).click();
  await expect(page.locator('[data-field="analysis-project"]')).toHaveText("Tumour atlas");
  await expect(page.locator("nav:visible li a[aria-current]")).toHaveText(["Projects"]);
  // Its page leads back to where it was.
  await page.getByRole("navigation", { name: "Breadcrumbs" }).getByRole("link", { name: "Tumour atlas" }).click();
  const added = page.locator("[data-analysis]").filter({ hasText: "Which trimmer" });
  await expect(added.locator('[data-field="last-run"]')).toHaveText("Never");
  // Those of other projects are not listed here.
  await page.goto("/projects/-?tab=analyses");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("No project");
  await expect(page.getByRole("button", { name: "Add an analysis" })).toBeVisible();
  await expect(page.locator('[data-analysis="1"]')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("an_analysis_is_added_renamed_and_filed_on_its_pages", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/analyses");
  await expect(page.locator('[data-analysis="1"]')).toBeVisible();
  await expect(page.getByLabel("Name")).toHaveCount(0);
  await page.getByRole("button", { name: "Add an analysis" }).click();
  await page.getByLabel("Name").fill("Which quantifier");
  await page.getByRole("button", { name: "Add the analysis" }).click();
  await expect(page).toHaveURL(/\/analyses\/\d+$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Which quantifier");
  await page.getByRole("button", { name: "Rename" }).click();
  await page.getByLabel("Name").fill("Which quantifier suits us");
  await page.getByRole("button", { name: "Save the name" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Which quantifier suits us");
  await page.getByRole("button", { name: "Change the project" }).click();
  await page.getByLabel("Project").selectOption("ATLAS");
  await page.getByRole("button", { name: "Save the project" }).click();
  await expect(page.locator('[data-field="analysis-project"]')).toHaveText("Tumour atlas");
  expect(errors).toEqual([]);
});

test("a_run_joins_an_analysis_from_its_page", async ({ page }) => {
  test.setTimeout(90_000);
  const errors = noBrowserErrors(page);
  const { run, done } = await startRun("ok");
  await done;
  await page.goto(`/runs/${run}`);
  await expect(page).toHaveURL(/\/runs\/[a-z][a-z0-9]*-(draft-)?\d+$/);
  const address = page.url();
  await editDetails(page);
  await page.getByLabel("Analysis").selectOption("1");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.locator('[data-field="run-analysis"]')).toHaveText("Batch 3 quantification");
  // It takes the analysis's project, and keeps its number.
  await expect(page.locator('[data-field="run-project"]')).toHaveText("Tumour atlas");
  expect(page.url()).toBe(address);
  // Out again, so the other tests see analysis 1 as the fixture left it.
  await editDetails(page);
  await expect(page.getByLabel("Project")).toHaveCount(0);
  await page.getByLabel("Analysis").selectOption("");
  await page.getByLabel("Project").selectOption("");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.locator('[data-field="run-analysis"]')).toHaveCount(0);
  await expect(page.locator('[data-field="run-project"]')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("an_analysis_page_starts_a_run_of_its_newest_pipeline_in_it", async ({ page }) => {
  test.setTimeout(120_000);
  const errors = noBrowserErrors(page);
  await page.goto("/analyses/1");
  // No pipeline of its own: the one its newest run used comes first.
  await page.getByRole("button", { name: "New run" }).click();
  const first = page.locator('[data-field="which-pipeline"] a').first();
  await expect(first).toHaveText(/^fanout.*as the newest run here$/);
  await first.click();
  await expect(page).toHaveURL(/\/pipelines\/fanout\/1\.0\/start\?analysis=1$/);
  await page.locator('[data-option="samplesheet"]').getByRole("radio", { name: "Use a CSV file" }).check();
  await page.locator('[data-option="samplesheet"]').getByRole("textbox").fill(`${fixture().s3}good/samples.csv`);
  const next = page.locator('[data-field="wizard-buttons"]').getByRole("button", { name: /^(Next|Check)/ });
  await next.click();
  await next.click();
  await expect(page.locator('[data-field="preview"]')).toContainText("3 rows");
  await next.click();
  // The analysis is chosen already, and decides the project.
  await expect(page.getByLabel("Analysis")).toHaveValue("1");
  await expect(page.getByLabel("Project")).toHaveCount(0);
  await expect(page.locator('[data-field="launch-analysis-project"]')).toHaveText("In Tumour atlas, the analysis's project.");
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect(page).toHaveURL(/\/runs\/fanout-\d+$/, { timeout: 45_000 });
  await expect(page.locator('[data-field="run-analysis"]')).toHaveText("Batch 3 quantification");
  await expect(page.locator('[data-field="run-project"]')).toHaveText("Tumour atlas");
  // Out again, so the other tests see analysis 1 as the fixture left it.
  await editDetails(page);
  await page.getByLabel("Analysis").selectOption("");
  await page.getByLabel("Project").selectOption("");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.locator('[data-field="run-analysis"]')).toHaveCount(0);
  await expect(page.locator('[data-field="run-project"]')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("the_launch_form_offers_every_analysis_and_any_pipeline_can_be_started_in_one", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/analyses/1");
  await page.getByRole("button", { name: "New run" }).click();
  await expect(page.locator('[data-field="which-pipeline"]').getByRole("link", { name: /^gated/ })).toHaveAttribute("href", /\/pipelines\/gated\/1\.0\/start\?analysis=1$/);
  // Chosen on the form itself, without the address.
  await page.goto("/pipelines/fanout/1.0/start");
  await page.locator('[data-option="samplesheet"]').getByRole("radio", { name: "Use a CSV file" }).check();
  await page.locator('[data-option="samplesheet"]').getByRole("textbox").fill(`${fixture().s3}good/samples.csv`);
  const next = page.locator('[data-field="wizard-buttons"]').getByRole("button", { name: /^(Next|Check)/ });
  await next.click();
  await next.click();
  await expect(page.locator('[data-field="preview"]')).toContainText("3 rows");
  await next.click();
  await expect(page.getByLabel("Analysis")).toHaveValue("");
  await expect(page.getByLabel("Project")).toBeVisible();
  await page.getByLabel("Analysis").selectOption("1");
  await expect(page.getByLabel("Project")).toHaveCount(0);
  await expect(page.locator('[data-field="launch-analysis-project"]')).toContainText("Tumour atlas");
  expect(errors).toEqual([]);
});

test("nothing_about_analyses_can_be_changed_without_allow_launch", async ({ page }) => {
  const f = fixture();
  await page.goto(`${f.url_no_launch}/analyses`);
  await expect(page.locator('[data-analysis="1"]')).toBeVisible();
  await expect(page.getByText("on the command line")).toBeVisible();
  await expect(page.getByRole("button", { name: "Add an analysis" })).toHaveCount(0);
  await page.goto(`${f.url_no_launch}/analyses/1`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Batch 3 quantification");
  await expect(page.getByRole("button", { name: "Rename" })).toHaveCount(0);
  await page.goto(`${f.url_no_launch}/runs/fanout-draft-1`);
  await expect(page.locator('[data-field="run-analysis"]')).toBeVisible();
  await runMenu(page);
  await expect(page.getByRole("button", { name: "Edit details" })).toHaveCount(0);
});

test("a_run_is_signed_off_on_its_page_and_its_analysis_shows_the_verdict", async ({ page }) => {
  test.setTimeout(90_000);
  const errors = noBrowserErrors(page);
  const { run, done } = await startRun("ok");
  await done;
  // An analysis of its own, so the other tests see analysis 1 unchanged.
  const base = fixture().url;
  const json = { "content-type": "application/json" };
  const added = await fetch(`${base}/api/v1/analyses`, {
    method: "POST",
    headers: json,
    body: JSON.stringify({ name: `Sign-off ${Date.now()}` }),
  });
  const { number } = (await added.json()) as { number: number };
  const filed = await fetch(`${base}/api/v1/runs/${run}/analysis`, { method: "POST", headers: json, body: JSON.stringify({ analysis: number }) });
  expect(filed.status).toBe(200);
  await page.goto(`/runs/${run}`);
  await expect(page.locator('[data-field="run-verdict"]')).toHaveCount(0);
  await page.getByRole("button", { name: "Sign off" }).click();
  await page.getByRole("radio", { name: /^Rejected/ }).check();
  // A reason is not asked for, and can be added afterwards.
  await page.getByRole("button", { name: "Save the verdict" }).click();
  await expect(page.locator('[data-field="run-verdict"]')).toHaveText(/^Rejected by someone in the web UI, \d+ \w+ \d{4}, \d\d:\d\d$/);
  await expect(page.locator('[data-field="run-verdict-badge"]')).toHaveText("Rejected");
  await page.getByRole("button", { name: "Sign off" }).click();
  await page.getByRole("radio", { name: /^Rejected/ }).check();
  await page.getByLabel("Reason").fill("wrong annotation");
  await page.getByRole("button", { name: "Save the verdict" }).click();
  await expect(page.locator('[data-field="run-verdict"]')).toHaveText(/^Rejected by someone in the web UI, .+\. “wrong annotation”$/);
  // The reason is there when the form opens again.
  await page.getByRole("button", { name: "Sign off" }).click();
  await expect(page.getByRole("radio", { name: /^Rejected/ })).toBeChecked();
  await expect(page.getByLabel("Reason")).toHaveValue("wrong annotation");
  await page.getByRole("button", { name: "Cancel" }).click();
  // Wherever the run or its files are shown, it no longer looks fine.
  const file = await (await openStep(page, "count")).locator("a", { hasText: "counts.txt" }).getAttribute("href");
  await page.goto("/");
  await expect(page.locator(`[data-run="${run}"] [data-field="verdict"]`)).toHaveText("Rejected");
  await page.goto(file ?? "");
  const maker = page.locator('[data-field="producer"]').filter({ has: page.locator(`[data-made-by="${run}"]`) });
  await expect(maker.locator('[data-field="producer-verdict"]')).toHaveText("Rejected: wrong annotation");
  await page.goto(`/runs/${run}`);
  // A run with a verdict stays in its analysis until the verdict is cleared.
  await editDetails(page);
  await page.getByLabel("Analysis").selectOption("");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.getByRole("alert")).toContainText("clear its verdict");
  // Accepted instead, and the analysis's page shows it.
  await page.getByRole("button", { name: "Sign off" }).click();
  await page.getByRole("radio", { name: /^Accepted/ }).check();
  await page.getByRole("button", { name: "Save the verdict" }).click();
  await expect(page.locator('[data-field="run-verdict"]')).toHaveText(/^Accepted by someone in the web UI, /);
  // Its history keeps the verdicts that were replaced, newest first.
  await page.getByRole("link", { name: "History" }).click();
  await expect(page.locator("[data-deed]")).toHaveText([/Accepted it$/, /Rejected it: “wrong annotation”$/, /Rejected it$/, /Moved it to the analysis Sign-off \d+$/, /Started the run$/]);
  await page.goto(`/analyses/${number}`);
  await expect(page.locator(`[data-run="${run}"] [data-field="verdict"]`)).toHaveText("Accepted");
  // It names the run to use where the analyses are listed. It is in no project.
  await page.goto("/projects/-?tab=analyses");
  const listed = page.locator(`[data-analysis="${number}"]`);
  await expect(listed.locator('[data-field="accepted"]')).toHaveText(/^TOY-DRAFT-\d+$/);
  await expect(listed.locator('[data-field="runs"]')).toHaveText("1");
  // Taken back, it has no verdict, and the history says so.
  await page.goto(`/runs/${run}?tab=history`);
  await page.getByRole("button", { name: "Sign off" }).click();
  await page.getByRole("radio", { name: /^No verdict/ }).check();
  await page.getByRole("button", { name: "Save the verdict" }).click();
  await expect(page.locator('[data-field="run-verdict"]')).toHaveCount(0);
  await expect(page.locator("[data-deed]").first()).toContainText("Took back the sign-off");
  expect(errors.filter((e) => !e.includes("409") && !e.includes("400"))).toEqual([]);
});

test("nobody_signs_off_without_allow_launch", async ({ page }) => {
  await page.goto(`${fixture().url_no_launch}/runs/${fixture().runs.fanout}`);
  await expect(page.locator('[data-field="run-analysis"]')).toBeVisible();
  await expect(page.getByRole("button", { name: "Sign off" })).toHaveCount(0);
});

test("someone_who_only_looks_is_not_offered_what_changes_a_run", async ({ page }) => {
  // It is in an analysis, so whoever may start runs can sign it off.
  const run = `/runs/${fixture().runs.fanout}`;
  await signIn(page, run, "priya@example.com");
  const actions = page.locator('[data-component="PageHeader"]').getByRole("button");
  await expect(page.getByRole("button", { name: "Sign off" })).toBeVisible();
  // Left first: a page that is logged out goes to the login by itself.
  await page.goto("about:blank");
  await page.context().clearCookies();
  await signIn(page, run, "lee@example.com");
  await expect(page.locator('[data-field="run-analysis"]')).toBeVisible();
  await page.waitForLoadState("networkidle");
  await expect(actions).toHaveCount(1);
  await runMenu(page);
  // The menu's own button, and the two things in it, which change nothing.
  await expect(actions).toHaveText(["⋯", "Compare with another run", "Copy the run's address"]);
});

test("a_long_reason_for_a_rejection_is_read_whole_beside_its_date", async ({ page }) => {
  const reason = "The samples of plates 3 and 4 were swapped";
  await page.route("**/api/v1/runs?*analysis=1*", async (route) => {
    const response = await route.fetch();
    const view = await response.json();
    for (const r of view) r.verdict = { verdict: { type: "rejected", reason }, by: { type: "operator" }, ts_ms: 1 };
    await route.fulfill({ response, json: view });
  });
  for (const width of [1280, 1440, 1920]) {
    await page.setViewportSize({ width, height: 800 });
    await page.goto("/analyses/1");
    const run = page.locator(`[data-run="${fixture().runs.fanout}"]`);
    const verdict = run.locator('[data-field="verdict-words"]');
    await expect(verdict).toHaveText(`Rejected: ${reason}`);
    const [words, date] = [await verdict.boundingBox(), await run.locator('[data-field="started"]').boundingBox()];
    const wide = await verdict.evaluate((el) => el.scrollWidth - el.clientWidth);
    expect(wide, `at ${width}`).toBeLessThanOrEqual(1);
    expect((words?.x ?? 0) + (words?.width ?? 0), `at ${width}`).toBeLessThanOrEqual(date?.x ?? 0);
  }
});

test("accepting_a_second_run_of_an_analysis_warns_that_one_is_accepted_already", async ({ page }) => {
  test.setTimeout(120_000);
  const base = fixture().url;
  const post = async (path: string, body: unknown) => {
    const r = await fetch(`${base}/api/v1/${path}`, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });
    expect(r.ok).toBe(true);
    return (await r.json()) as { number: number };
  };
  const { number } = await post("analyses", { name: `Two accepted ${Date.now()}` });
  const runs: string[] = [];
  for (let i = 0; i < 2; i++) {
    const { run, done } = await startRun("ok");
    await done;
    await post(`runs/${run}/analysis`, { analysis: number });
    runs.push(run);
  }
  const accept = async (run: string | undefined) => {
    await page.goto(`/runs/${run ?? ""}`);
    await page.getByRole("button", { name: "Sign off" }).click();
    await page.getByRole("radio", { name: /^Accepted/ }).check();
  };
  const warning = page.locator('[data-field="already-accepted"]');
  const save = async () => {
    await page.getByRole("button", { name: "Save the verdict" }).click();
    await expect(page.locator('[data-field="run-verdict"]')).toContainText("Accepted");
  };
  await accept(runs[0]);
  await expect(page.getByRole("button", { name: "Save the verdict" })).toBeVisible();
  await expect(warning).toHaveCount(0);
  await save();
  await accept(runs[1]);
  await expect(warning).toContainText("already accepted in this analysis");
  // It is a warning: two batches may both be right.
  await save();
  await page.goto(`/analyses/${number}`);
  await expect(page.getByText(/^2 runs are accepted: /)).toBeVisible();
});

test("a_run_that_failed_cannot_be_accepted", async ({ page }) => {
  // In analysis 1 only on this page, and nothing is saved.
  await page.route(/\/api\/v1\/runs\/[^/?]+$/, async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...(await response.json()), analysis: 1 } });
  });
  await page.goto(`/runs/${runAt("failed")}`);
  await page.getByRole("button", { name: "Sign off" }).click();
  await expect(page.getByText("Only a run that succeeded can be accepted.")).toBeVisible();
  await expect(page.getByRole("radio")).toHaveCount(2);
  await expect(page.getByRole("radio", { name: /^Accepted/ })).toHaveCount(0);
  await expect(page.getByRole("radio", { name: /^Rejected/ })).toBeChecked();
});
