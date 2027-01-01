// The launch wizard (ARCHITECTURE.md §15): its steps
// come from the pipeline; Next waits until a step is complete; Review
// checks everything and links problems back to their step; Start starts
// the reviewed run. Over the fixture's pipelines and its batches in
// LocalStack: `good/`, `bad/` (a missing file and an empty prefix),
// `fastq/` and `wide-batch/`.
import AxeBuilder from "@axe-core/playwright";
import { mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test, type Page } from "@playwright/test";
import { fixture, noBrowserErrors, runs, signIn } from "./fixture";

const field = (page: Page, option: string) => page.locator(`[data-option="${option}"]`);
const current = (page: Page) => page.locator('[data-field="steps"] [aria-current="step"]');
const next = (page: Page) => page.locator('[data-field="wizard-buttons"]').getByRole("button", { name: /^(Next|Check)/ });

async function steps(page: Page): Promise<string[]> {
  return page.locator('[data-field="steps"] li').evaluateAll((li) => li.map((l) => l.getAttribute("data-step-name") ?? ""));
}

async function useFile(page: Page, option: string, value: string) {
  await field(page, option).getByRole("radio", { name: "Use a CSV file" }).check();
  await field(page, option).getByRole("textbox").fill(value);
}

async function build(page: Page, folder: string) {
  const sheet = field(page, "samplesheet");
  await sheet.getByRole("radio", { name: "Build it from a folder of FASTQ files" }).check();
  await sheet.getByLabel("Folder", { exact: true }).fill(folder);
  await sheet.getByRole("button", { name: "Build rows" }).click();
}

test("a_launch_form_has_a_step_for_each_kind_of_input", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/pipelines/fanout/1.0");
  await page.getByRole("link", { name: "New run" }).click();
  await expect(page).toHaveURL(/\/pipelines\/fanout\/1\.0\/start$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Start fanout 1.0");
  // Polled: the steps appear once the pipeline has loaded.
  await expect.poll(() => steps(page)).toEqual(["Samplesheet", "Inputs", "Review", "Start"]);
  await expect(current(page)).toHaveAttribute("data-step-name", "Samplesheet");
  // Not every pipeline takes a table: this one starts from its inputs.
  await page.goto("/pipelines/gated/1.0/start");
  // Polled: the steps appear once the pipeline has loaded.
  await expect.poll(() => steps(page)).toEqual(["Inputs", "Review", "Start"]);
  await expect(field(page, "data")).toContainText("Required.");
  expect(errors).toEqual([]);
});

/** Answers as a server that takes no files from its own computer. */
async function s3Only(page: Page) {
  await page.route("**/api/v1/permissions", async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...((await response.json()) as object), local_files: false } });
  });
}

test("a_server_with_logins_accepts_only_s3_locations", async ({ page }) => {
  await signIn(page, "/pipelines/fanout/1.0/start", "priya@example.com");
  await expect(field(page, "samplesheet")).toContainText("CSV file in S3");
  await expect(field(page, "samplesheet")).toContainText("reads: a file: its s3:// address, or its path from the samplesheet's folder");
  await expect(field(page, "samplesheet")).not.toContainText("on the computer");
  await useFile(page, "samplesheet", "/data/samples.csv");
  await next(page).click();
  await expect(field(page, "samplesheet").getByRole("alert")).toHaveText(
    "Give an s3:// location, such as s3://lab-data/2026-11-10/samples.csv",
  );
  await expect(current(page)).toHaveAttribute("data-step-name", "Samplesheet");
});

test("a_run_starts_on_files_from_the_computer_elrio_runs_on", async ({ page }) => {
  test.setTimeout(120_000);
  const errors = noBrowserErrors(page);
  // The samplesheet and its data/ folder, as a person has them on a laptop.
  const batch = fixture().pipelines.fanout;
  await page.goto("/pipelines/fanout/1.0/start");
  const sheet = field(page, "samplesheet");
  await useFile(page, "samplesheet", "samples.csv");
  await expect(sheet).toContainText("A path on the computer that elrio runs on, or an address in S3.");
  await next(page).click();
  await expect(sheet.getByRole("alert")).toHaveText(
    "Give the file's whole path, such as ~/data/samples.csv, or an s3:// location, such as s3://lab-data/2026-11-10/samples.csv",
  );
  // Typed, it opens the folder that the file is in.
  await sheet.getByRole("textbox").fill(`${batch}/samples.csv`);
  await sheet.getByRole("button", { name: "Browse" }).click();
  const list = sheet.getByRole("list", { name: "Files" });
  await list.getByRole("button", { name: "data/" }).click();
  await expect(list).toContainText("alpha_1.txt");
  await list.getByRole("button", { name: "↑ up" }).click();
  await sheet.getByRole("textbox").fill("");
  await list.getByRole("button", { name: /^samples\.csv/ }).click();
  await expect(sheet.getByRole("textbox")).toHaveValue(`${batch}/samples.csv`);
  await next(page).click();
  await next(page).click();
  const preview = page.locator('[data-field="preview"]');
  await expect(preview).toContainText("samplesheet: 3 rows: alpha, beta, gamma");
  await next(page).click();
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect(page).toHaveURL(/\/runs\/fanout-\d+$/, { timeout: 45_000 });
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded", { timeout: 60_000 });
  // Run again has the same file ready.
  await page.getByRole("link", { name: "Run again" }).click();
  await expect(sheet.getByRole("textbox")).toHaveValue(`${batch}/samples.csv`);
  await expect(page.locator('[data-field="was-local"]')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("a_folder_on_the_computer_makes_a_samplesheet", async ({ page }) => {
  const batch = mkdtempSync(join(tmpdir(), "elrio batch "));
  mkdirSync(join(batch, "reads"));
  for (const sample of ["alpha", "beta"]) writeFileSync(join(batch, "reads", `${sample}.fastq.gz`), sample);
  await page.goto("/pipelines/fanout/1.0/start");
  const sheet = field(page, "samplesheet");
  await sheet.getByRole("radio", { name: "Build it from a folder of FASTQ files" }).check();
  await sheet.getByLabel("Folder", { exact: true }).fill(batch);
  await sheet.getByRole("button", { name: "Browse" }).click();
  await sheet.getByRole("list", { name: "Files" }).getByRole("button", { name: "reads/" }).click();
  await expect(sheet.getByRole("list", { name: "Files" })).toContainText("alpha.fastq.gz");
  await sheet.getByRole("button", { name: "Use this folder" }).click();
  await expect(sheet.getByLabel("Folder", { exact: true })).toHaveValue(`${batch}/reads/`);
  await sheet.getByRole("button", { name: "Build rows" }).click();
  await expect(sheet.locator("[data-row]")).toHaveCount(2);
  await sheet.getByLabel("Set mode for every row").selectOption("upper");
  await next(page).click();
  await next(page).click();
  const preview = page.locator('[data-field="preview"]');
  await expect(preview).toContainText("samplesheet: 2 rows: alpha, beta");
  await preview.getByText(/files to read/).click();
  await expect(preview).toContainText(`${batch}/reads/alpha.fastq.gz`);
});

test("browse_opens_the_home_folder_when_the_field_is_empty", async ({ page }) => {
  await page.route("**/api/v1/folders?*", (route) => {
    const asked = new URL(route.request().url()).searchParams.get("location") ?? "";
    // As elrio answers: `~/` by the home folder's own path.
    const location = asked === "~/" ? "/home/priya/" : asked;
    const folders: Record<string, string[]> = { "/home/priya/": ["/home/priya/batch/"], "/home/": ["/home/priya/"], "/": ["/home/"] };
    return route.fulfill({ json: { location, folders: folders[location] ?? [], files: [] } });
  });
  await page.goto("/pipelines/fanout/1.0/start");
  const sheet = field(page, "samplesheet");
  await sheet.getByRole("radio", { name: "Use a CSV file" }).check();
  await sheet.getByRole("button", { name: "Browse" }).click();
  const list = sheet.getByRole("list", { name: "Files" });
  await expect(sheet).toContainText("/home/priya/");
  await expect(list.getByRole("button", { name: "batch/", exact: true })).toBeVisible();
  // Up as far as the top folder, and no further.
  await list.getByRole("button", { name: "↑ up" }).click();
  await list.getByRole("button", { name: "priya/", exact: true }).waitFor();
  await list.getByRole("button", { name: "↑ up" }).click();
  await list.getByRole("button", { name: "home/", exact: true }).waitFor();
  await expect(list.getByRole("button", { name: "↑ up" })).toHaveCount(0);
});

test("a_file_can_be_chosen_by_browsing_s3", async ({ page }) => {
  const s3 = fixture().s3;
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${s3}good/`);
  await field(page, "samplesheet").getByRole("button", { name: "Browse" }).click();
  const list = field(page, "samplesheet").getByRole("list", { name: "Files" });
  await expect(list).toContainText("data/");
  await list.getByRole("button", { name: /^samples\.csv/ }).click();
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue(`${s3}good/samples.csv`);
});

test("browsing_says_how_many_files_are_not_shown", async ({ page }) => {
  await page.route("**/api/v1/folders?*", (route) =>
    route.fulfill({
      json: {
        location: "s3://lab/big/",
        folders: [],
        files: [{ name: "A_1.fastq.gz", location: "s3://lab/big/A_1.fastq.gz", size: 4 }],
        not_listed: 1203,
      },
    }),
  );
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", "s3://lab/big/");
  await field(page, "samplesheet").getByRole("button", { name: "Browse" }).click();
  await expect(field(page, "samplesheet")).toContainText("1,203 more not shown. Type the address instead.");
});

test("review_lists_each_problem_with_a_link_to_fix_it", async ({ page }) => {
  const s3 = fixture().s3;
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${s3}bad/samples.csv`);
  await next(page).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Inputs");
  await field(page, "prefix").getByRole("textbox").fill(`${s3}bad/prefix.txt`);
  await next(page).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Review");
  const problems = page.locator('[data-field="problems"] li');
  await expect(problems).toHaveCount(2);
  await expect(problems.filter({ hasText: "gone.txt" })).toContainText(`gamma's reads file ${s3}bad/data/gone.txt cannot be found`);
  await expect(page.getByRole("button", { name: "Start the run" })).toHaveCount(0);
  // The link leads to the field, which shows the problem.
  await problems.filter({ hasText: "is empty" }).getByRole("button", { name: "Fix in Inputs" }).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Inputs");
  await expect(field(page, "prefix").getByRole("alert")).toHaveText(`${s3}bad/prefix.txt is empty`);
});

test("the_form_says_which_steps_wait_for_a_table_that_the_run_makes", async ({ page }) => {
  await page.goto("/pipelines/parts/1.0/start");
  await next(page).click();
  const preview = page.locator('[data-field="preview"]');
  await expect(preview.locator('[data-step="each"]')).toHaveText("each runs up to 50 times, after list makes its table");
  await next(page).click();
  await expect(page.locator('[data-field="start-line"]')).toContainText(
    "repeat once, list once, each up to 50 times. How many times each runs depends on the table that list makes.",
  );
});

test("the_form_shows_the_preview_and_starts_that_run", async ({ page }) => {
  test.setTimeout(120_000);
  const errors = noBrowserErrors(page);
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  await next(page).click();
  // The prefix is left as the pipeline's own.
  await next(page).click();
  const preview = page.locator('[data-field="preview"]');
  await expect(preview).toContainText("samplesheet: 3 rows: alpha, beta, gamma");
  await expect(preview.locator('[data-step="transform"]')).toContainText("3 times");
  await expect(preview.locator('[data-step="report"]')).toContainText("once");
  await next(page).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Start");
  await expect(page.locator('[data-field="start-line"]')).toContainText("Start fanout 1.0 over 3 rows");
  // Filed in a project, with a title (ARCHITECTURE.md §18).
  // No project unless one is chosen.
  await expect(page.getByLabel("Project")).toHaveValue("");
  await page.getByLabel("Project").selectOption("ATLAS");
  await page.getByLabel("Title").fill("From the form");
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect(page).toHaveURL(/\/runs\/fanout-\d+$/, { timeout: 45_000 });
  await expect(page.locator('[data-field="run-state"]')).toHaveText(/Running|Succeeded/);
  await expect(page.locator('[data-field="run-title"]')).toHaveText("From the form");
  // The form remembers the project last chosen.
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  await next(page).click();
  await next(page).click();
  await expect(page.locator('[data-field="preview"]')).toContainText("3 rows");
  await next(page).click();
  await expect(page.getByLabel("Project")).toHaveValue("ATLAS");
  expect(errors).toEqual([]);
});

test("a_step_that_asks_for_more_memory_than_docker_has_is_warned_about_before_starting", async ({ page }) => {
  const errors = noBrowserErrors(page);
  // As a laptop's elrio serve answers when Docker has 7,839 MB
  // (crates/cli/tests/docker_memory.rs covers the server itself).
  const warning =
    "transform asks for 16,000 MB of memory, but Docker has 7,839 MB, so it would be stopped if it used more. Give Docker more memory in Docker Desktop's Settings, under Resources, or run it on the team's install.";
  await page.route("**/api/v1/launches/preview", async (route) => {
    const res = await route.fetch();
    await route.fulfill({ response: res, json: { ...(await res.json()), warnings: [warning] } });
  });
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  await next(page).click();
  await next(page).click();
  await expect(page.locator('[data-field="preview"]')).toContainText("3 rows");
  await next(page).click();
  const warned = page.locator('[data-field="launch-warnings"]');
  await expect(warned).toContainText(warning);
  // A warning, not a refusal: the run can still be started.
  await expect(page.getByRole("button", { name: "Start the run" })).toBeEnabled();
  expect(errors).toEqual([]);
});

test("starting_is_off_without_allow_launch_but_the_form_still_checks", async ({ page }) => {
  const f = fixture();
  await page.goto(`${f.url_no_launch}/pipelines/fanout/1.0/start`);
  // Said before any work goes into the form.
  await expect(page.getByText("Starting runs is switched off")).toBeVisible();
  await expect(current(page)).toHaveAttribute("data-step-name", "Samplesheet");
  await useFile(page, "samplesheet", `${f.s3}good/samples.csv`);
  await next(page).click();
  await next(page).click();
  await expect(page.locator('[data-field="preview"]')).toContainText("3 rows");
  await next(page).click();
  await expect(page.getByRole("button", { name: "Start the run" })).toBeDisabled();
  await expect(page.getByText("Starting runs is switched off")).toBeVisible();
});

test("the_form_builds_a_samplesheet_from_a_folder", async ({ page }) => {
  test.setTimeout(120_000);
  const errors = noBrowserErrors(page);
  await page.goto("/pipelines/fanout/1.0/start");
  await build(page, `${fixture().s3}fastq/`);
  const sheet = field(page, "samplesheet");
  const rows = sheet.locator("[data-row]");
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0).getByLabel("sample", { exact: true })).toHaveValue("alpha");
  await expect(rows.nth(0)).toContainText("alpha.fastq.gz");
  const a11y = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21aa"]).analyze();
  expect(a11y.violations.map((v) => v.id)).toEqual([]);
  await rows.nth(0).getByLabel("mode", { exact: true }).selectOption("upper");
  await rows.nth(1).getByLabel("mode", { exact: true }).selectOption("lower");
  await rows.nth(1).getByLabel("sample", { exact: true }).fill("beta2");
  await rows.nth(0).getByRole("button", { name: "Remove" }).click();
  await next(page).click();
  await next(page).click();
  await expect(page.locator('[data-field="preview"]')).toContainText("samplesheet: 1 row: beta2");
  await next(page).click();
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect(page).toHaveURL(/\/runs\/fanout-\d+$/, { timeout: 45_000 });
  expect(errors).toEqual([]);
});

test("one_control_sets_a_column_for_every_sample", async ({ page }) => {
  await page.goto("/pipelines/wide/1.0/start");
  await build(page, `${fixture().s3}wide-batch/`);
  const sheet = field(page, "samplesheet");
  await expect(sheet.locator('[data-field="found"]')).toHaveText("104 rows from 209 FASTQ files; 8 sample values have two lanes");
  await expect(sheet.getByText("SRX1609999_liver_rep1_S97_L001_R1_001.fastq.gz")).toBeVisible();
  const rows = sheet.locator("[data-row]");
  await expect(rows).toHaveCount(104);
  await expect(sheet.locator('[data-field="missing"]')).toHaveText("104 rows need a strandedness");
  await sheet.getByLabel("Set strandedness for every row").selectOption("reverse");
  await expect(sheet.locator('[data-field="missing"]')).toHaveText("Every row has a strandedness");
  await expect(rows.nth(0).getByLabel("strandedness", { exact: true })).toHaveValue("reverse");
  await expect(rows.nth(103).getByLabel("strandedness", { exact: true })).toHaveValue("reverse");
  await rows.nth(5).getByLabel("strandedness", { exact: true }).selectOption("forward");
  await expect(rows.nth(5).getByLabel("strandedness", { exact: true })).toHaveValue("forward");
  await expect(rows.nth(4).getByLabel("strandedness", { exact: true })).toHaveValue("reverse");
});

/** Answers as a pipeline whose table has "prefill": { "mode": "lower" }. */
async function prefilled(page: Page) {
  await page.route("**/api/v1/tables/from-folder?*", async (route) => {
    const response = await route.fetch();
    const built = (await response.json()) as { columns: { name: string }[] };
    const columns = built.columns.map((c) => (c.name === "mode" ? { ...c, prefill: "lower" } : c));
    await route.fulfill({ response, json: { ...built, columns } });
  });
}

test("building_the_rows_again_keeps_what_the_person_chose", async ({ page }) => {
  await prefilled(page);
  await page.goto("/pipelines/fanout/1.0/start");
  await build(page, `${fixture().s3}fastq/`);
  const sheet = field(page, "samplesheet");
  const rows = sheet.locator("[data-row]");
  await expect(rows).toHaveCount(2);
  await rows.nth(0).getByLabel("mode", { exact: true }).selectOption("upper");
  await rows.nth(0).getByLabel("sample", { exact: true }).fill("renamed");
  await rows.nth(1).getByRole("button", { name: "Remove" }).click();
  await expect(rows).toHaveCount(1);
  await sheet.getByRole("button", { name: "Build rows" }).click();
  // The removed row is back, as new; the other is as it was left.
  await expect(rows).toHaveCount(2);
  await expect(rows.nth(0).getByLabel("mode", { exact: true })).toHaveValue("upper");
  await expect(rows.nth(0).getByLabel("sample", { exact: true })).toHaveValue("renamed");
  await expect(rows.nth(1).getByLabel("mode", { exact: true })).toHaveValue("lower");
  await expect(rows.nth(1).getByLabel("sample", { exact: true })).toHaveValue("beta");
});

test("a_column_starts_with_the_value_its_pipeline_gives", async ({ page }) => {
  await prefilled(page);
  await page.goto("/pipelines/fanout/1.0/start");
  await build(page, `${fixture().s3}fastq/`);
  const sheet = field(page, "samplesheet");
  const rows = sheet.locator("[data-row]");
  await expect(rows).toHaveCount(2);
  for (const i of [0, 1]) await expect(rows.nth(i).getByLabel("mode", { exact: true })).toHaveValue("lower");
  await expect(sheet.locator('[data-field="missing"]')).toHaveText("Every row has a mode");
  // The person can still choose another.
  await rows.nth(0).getByLabel("mode", { exact: true }).selectOption("upper");
  await next(page).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Inputs");
  const asked = page.waitForRequest("**/api/v1/launches/preview");
  await next(page).click();
  const sent = (await asked).postDataJSON() as { tables: Record<string, string> };
  const lines = sent.tables.samplesheet!.trim().split("\n").slice(1);
  expect(lines.map((l) => l.split(",").pop())).toEqual(["upper", "lower"]);
});

test("next_waits_until_nothing_is_missing", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0/start");
  await build(page, `${fixture().s3}fastq/`);
  const sheet = field(page, "samplesheet");
  await expect(sheet.locator("[data-row]")).toHaveCount(2);
  await next(page).click();
  await expect(sheet.getByRole("alert")).toHaveText("2 rows need a mode");
  await expect(current(page)).toHaveAttribute("data-step-name", "Samplesheet");
  await sheet.getByLabel("Set mode for every row").selectOption("upper");
  await next(page).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Inputs");
  // A finished step can be gone back to.
  await page.locator('[data-field="steps"]').getByRole("button", { name: /Samplesheet/ }).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Samplesheet");
  await expect(sheet.locator("[data-row]")).toHaveCount(2);
});

test("the_buttons_stay_in_view_with_96_rows", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/pipelines/wide/1.0/start");
  await build(page, `${fixture().s3}wide-batch/`);
  await expect(field(page, "samplesheet").locator("[data-row]")).toHaveCount(104);
  await expect(next(page)).toBeInViewport();
  await expect(page.locator('[data-field="steps"]')).toBeInViewport();
  expect(await page.evaluate(() => document.documentElement.scrollHeight)).toBeLessThanOrEqual(800);
});

test("a_pipeline_without_tables_starts_from_its_inputs", async ({ page }) => {
  await page.goto("/pipelines/gated/1.0/start");
  // A required input cannot be left empty.
  await next(page).click();
  await expect(field(page, "data").getByRole("alert")).toHaveText("data must be given");
  await field(page, "data").getByRole("textbox").fill(`${fixture().s3}good/data/alpha_1.txt`);
  await next(page).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Review");
  await expect(page.locator('[data-field="preview"]')).toContainText("choose runs once");
  await expect(page.locator('[data-field="preview"]')).not.toContainText(" rows");
});

test("a_table_is_built_from_a_folder_only_where_its_pipeline_allows", async ({ page }) => {
  // fanout 1.0 says its table can be built from FASTQ files; 2.0 does not.
  await page.goto("/pipelines/fanout/1.0/start");
  await expect(field(page, "samplesheet").getByRole("radio")).toHaveCount(2);
  await page.goto("/pipelines/fanout/2.0/start");
  await expect(field(page, "samplesheet").getByRole("radio")).toHaveCount(0);
  await expect(field(page, "samplesheet").getByRole("textbox")).toBeVisible();
  await expect(page.getByText("FASTQ")).toHaveCount(0);
});

test("a_person_whose_role_starts_no_runs_is_told_at_once", async ({ page }) => {
  const f = fixture();
  await page.goto(`${f.url_logins}/pipelines/fanout/1.0/start`);
  await page.getByLabel("Email", { exact: true }).fill("lee@example.com");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByText("Your role does not start runs")).toBeVisible();
  // No form to fill in for nothing, and no button that leads to one.
  await expect(page.locator('[data-field="wizard-buttons"]')).toHaveCount(0);
  for (const path of ["/pipelines", "/pipelines/fanout/1.0", "/analyses/1"]) {
    await page.goto(`${f.url_logins}${path}`);
    await expect(page.getByText("Loading…")).toHaveCount(0);
    await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
    await expect(page.getByRole("link", { name: "New run" }), path).toHaveCount(0);
  }
});

test("a_role_that_starts_no_runs_is_named_though_starting_is_off_too", async ({ page }) => {
  // As a server with logins and no --allow-launch answers a member.
  await page.route("**/api/v1/permissions", async (route) => {
    const response = await route.fetch();
    const account = { number: 3, name: "Lee Park", email: "lee@example.com", role: "member", removed: false };
    await route.fulfill({ response, json: { ...((await response.json()) as object), can_change: false, can: [], account } });
  });
  await page.goto("/pipelines/fanout/1.0/start");
  await expect(page.getByText("Your role does not start runs")).toBeVisible();
  await expect(page.locator('[data-field="wizard-buttons"]')).toHaveCount(0);
});

test("browse_says_what_it_needs_and_opens_a_bucket_without_its_slash", async ({ page }) => {
  const asked: string[] = [];
  await page.route("**/api/v1/folders?*", (route) => {
    const location = new URL(route.request().url()).searchParams.get("location") ?? "";
    asked.push(location);
    return route.fulfill({ json: { location, folders: [`${location}batch/`], files: [], not_listed: 0 } });
  });
  await s3Only(page);
  await page.goto("/pipelines/fanout/1.0/start");
  const sheet = field(page, "samplesheet");
  await sheet.getByRole("radio", { name: "Use a CSV file" }).check();
  await sheet.getByRole("button", { name: "Browse" }).click();
  await expect(sheet.getByRole("alert")).toContainText("Type a bucket's address first, such as s3://lab-data/");
  await sheet.getByRole("textbox").fill("s3://lab");
  await sheet.getByRole("button", { name: "Browse" }).click();
  await expect(sheet.getByRole("list", { name: "Files" })).toContainText("batch/");
  await expect(sheet.getByRole("alert")).toHaveCount(0);
  expect(asked).toEqual(["s3://lab/"]);
  // The next empty field opens where the last one was.
  await sheet.getByRole("textbox").fill("");
  await page.reload();
  await sheet.getByRole("radio", { name: "Use a CSV file" }).check();
  await sheet.getByRole("button", { name: "Browse" }).click();
  await expect(sheet.getByRole("list", { name: "Files" })).toContainText("batch/");
});

test("a_folder_of_fastq_files_can_be_browsed_to", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0/start");
  const sheet = field(page, "samplesheet");
  await sheet.getByRole("radio", { name: "Build it from a folder of FASTQ files" }).check();
  await sheet.getByLabel("Folder", { exact: true }).fill(fixture().s3);
  await sheet.getByRole("button", { name: "Browse" }).click();
  await sheet.getByRole("list", { name: "Files" }).getByRole("button", { name: "fastq/" }).click();
  await expect(sheet.getByRole("list", { name: "Files" })).toContainText("alpha.fastq.gz");
  await sheet.getByRole("button", { name: "Use this folder" }).click();
  await expect(sheet.getByLabel("Folder", { exact: true })).toHaveValue(`${fixture().s3}fastq/`);
  await sheet.getByRole("button", { name: "Build rows" }).click();
  await expect(sheet.locator("[data-row]")).toHaveCount(2);
});

test("the_review_lists_the_steps_in_the_order_they_run", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  await next(page).click();
  await next(page).click();
  const listed = page.locator('[data-field="preview"] [data-step]');
  await expect(listed).toHaveCount(5);
  const order = await listed.evaluateAll((li) => li.map((l) => l.getAttribute("data-step") ?? ""));
  const at = (s: string) => order.indexOf(s);
  expect(at("merge")).toBeLessThan(at("transform"));
  expect(at("prefix")).toBeLessThan(at("transform"));
  expect(at("transform")).toBeLessThan(at("count"));
  expect(at("count")).toBeLessThan(at("report"));
});

test("run_again_fills_in_the_form_with_what_the_run_was_given", async ({ page }) => {
  test.setTimeout(120_000);
  const errors = noBrowserErrors(page);
  await page.goto("/pipelines/fanout/1.0/start");
  await build(page, `${fixture().s3}fastq/`);
  const rows = field(page, "samplesheet").locator("[data-row]");
  await expect(rows).toHaveCount(2);
  for (const i of [0, 1]) await rows.nth(i).getByLabel("mode", { exact: true }).selectOption("upper");
  await next(page).click();
  await field(page, "prefix").getByRole("textbox").fill(`${fixture().s3}good/prefix.txt`);
  await next(page).click();
  await next(page).click();
  await page.getByLabel("Title").fill("Batch 7");
  await page.getByLabel("Project").selectOption("ATLAS");
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect(page.locator('[data-field="run-title"]')).toHaveText("Batch 7", { timeout: 60_000 });
  const first = page.url();
  // Another project was chosen last in this browser: the run's own counts.
  await page.evaluate(() => localStorage.setItem("elrio:last-project", ""));
  // Only once it has ended.
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded", { timeout: 60_000 });
  await page.getByRole("link", { name: "Run again" }).click();
  await expect(page.locator('[data-field="like"]')).toContainText(/Filled in with what FANOUT-\d+ was given\. Every step runs again\./);
  // The table built from the folder, as it was, and the other input.
  await expect(field(page, "samplesheet").locator('[data-field="kept-sheet"]')).toContainText(/The samplesheet built for FANOUT-\d+: 2 rows/);
  await next(page).click();
  await expect(field(page, "prefix").getByRole("textbox")).toHaveValue(`${fixture().s3}good/prefix.txt`);
  await next(page).click();
  await expect(page.locator('[data-field="preview"]')).toContainText("samplesheet: 2 rows: alpha, beta");
  await next(page).click();
  await expect(page.getByLabel("Title")).toHaveValue("Batch 7");
  await expect(page.getByLabel("Project")).toHaveValue("ATLAS");
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect(page.locator('[data-field="run-title"]')).toHaveText("Batch 7", { timeout: 60_000 });
  expect(page.url()).not.toBe(first);
  // Every step ran: nothing came from the first run unasked.
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded", { timeout: 60_000 });
  await expect(page.getByText("reused")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("run_again_says_which_file_was_on_a_computer", async ({ page }) => {
  await s3Only(page);
  const run = fixture().runs.fanout;
  await page.route(`**/api/v1/runs/${run}`, async (route) => {
    const response = await route.fetch();
    const view = (await response.json()) as object;
    await route.fulfill({ response, json: { ...view, samplesheets: { samples: "/home/priya/batch/samples.csv" }, sources: [] } });
  });
  await page.goto(`/pipelines/fanout/1.0/start?like=${run}`);
  const sheet = field(page, "samplesheet");
  await expect(sheet.locator('[data-field="was-local"]')).toHaveText(
    "The earlier run read /home/priya/batch/samples.csv from a computer. Here it has to be in S3.",
  );
  await sheet.getByRole("textbox").fill("s3://lab/samples.csv");
  await expect(sheet.locator('[data-field="was-local"]')).toHaveCount(0);
});

test("a_run_that_cannot_be_read_leaves_the_form_usable", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0/start?like=FANOUT-99999");
  await expect(page.getByText("The form is empty, because the run to copy could not be read")).toBeVisible();
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue("");
});

test("run_again_keeps_the_runs_analysis", async ({ page }) => {
  const s3 = fixture().s3;
  await page.route(`**/api/v1/runs/${fixture().runs.fanout}`, async (route) => {
    const response = await route.fetch();
    const view = (await response.json()) as object;
    await route.fulfill({ response, json: { ...view, analysis: 1, samplesheets: { samples: `${s3}good/samples.csv` }, sources: [] } });
  });
  await page.goto(`/pipelines/fanout/1.0/start?like=${fixture().runs.fanout}`);
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue(`${s3}good/samples.csv`);
  for (let i = 0; i < 2; i++) await next(page).click();
  await expect(page.locator('[data-field="preview"]')).toContainText("3 rows");
  await next(page).click();
  await expect(page.getByLabel("Analysis")).toHaveValue("1");
});

test("run_again_waits_for_a_server_that_is_away", async ({ page }) => {
  const s3 = fixture().s3;
  const run = fixture().runs.fanout;
  let away = true;
  await page.route(`**/api/v1/runs/${run}`, async (route) => {
    if (away) return route.fulfill({ status: 503, json: { error: "the database is away" } });
    const response = await route.fetch();
    const view = (await response.json()) as object;
    return route.fulfill({ response, json: { ...view, samplesheets: { samples: `${s3}good/samples.csv` }, sources: [] } });
  });
  await page.goto(`/pipelines/fanout/1.0/start?like=${run}`);
  await expect(page.getByText("The run to copy can't be read just now.")).toBeVisible();
  // No empty form, which would start a run on the pipeline's own files.
  await expect(field(page, "samplesheet")).toHaveCount(0);
  await expect(page.getByRole("link", { name: "Start with an empty form" })).toHaveAttribute("href", /\/start$/);
  away = false;
  await expect(page.locator('[data-field="like"]')).toBeVisible({ timeout: 10_000 });
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue(`${s3}good/samples.csv`);
});

test("back_and_reload_keep_what_was_filled_in", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/pipelines");
  await page.goto("/pipelines/fanout/1.0/start");
  await build(page, `${fixture().s3}fastq/`);
  const rows = field(page, "samplesheet").locator("[data-row]");
  for (const i of [0, 1]) await rows.nth(i).getByLabel("mode", { exact: true }).selectOption("upper");
  await rows.nth(1).getByLabel("sample", { exact: true }).fill("beta-renamed");
  await next(page).click();
  await next(page).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Review");
  await expect(page.locator('[data-field="preview"]')).toContainText("beta-renamed");
  await next(page).click();
  await page.getByLabel("Title").fill("Batch 8");
  // The browser's Back goes one step back, and not out of the form.
  await page.goBack();
  await expect(current(page)).toHaveAttribute("data-step-name", "Review");
  await page.goBack();
  await expect(current(page)).toHaveAttribute("data-step-name", "Inputs");
  await page.goBack();
  await expect(rows.nth(1).getByLabel("sample", { exact: true })).toHaveValue("beta-renamed");
  // Opened again, at the review: checked again, and still all there.
  await page.goForward();
  await page.goForward();
  await expect(page.locator('[data-field="preview"]')).toContainText("beta-renamed");
  await page.reload();
  await expect(current(page)).toHaveAttribute("data-step-name", "Review");
  await expect(page.locator('[data-field="preview"]')).toContainText("beta-renamed");
  await next(page).click();
  await expect(page.getByLabel("Title")).toHaveValue("Batch 8");
  // Another page and back.
  await page.goto("/pipelines");
  await page.goto("/pipelines/fanout/1.0/start");
  await expect(rows.nth(1).getByLabel("sample", { exact: true })).toHaveValue("beta-renamed");
  await expect(page.locator('[data-field="draft"]')).toContainText("As you left it in this tab.");
  await page.getByRole("button", { name: "Empty the form" }).click();
  await expect(rows).toHaveCount(0);
  await page.reload();
  await expect(field(page, "samplesheet")).toBeVisible();
  await expect(rows).toHaveCount(0);
  await expect(page.locator('[data-field="draft"]')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("a_form_that_started_a_run_is_empty_again", async ({ page }) => {
  test.setTimeout(90_000);
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  for (let i = 0; i < 3; i++) await next(page).click();
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect(page).toHaveURL(/\/runs\/fanout-\d+$/, { timeout: 45_000 });
  // Back from the run does not offer to start it once more.
  await page.goBack();
  await expect(page.locator('[data-field="steps"]')).toBeVisible();
  await expect(page.getByRole("button", { name: "Start the run" })).toHaveCount(0);
  // It opens at its first step, and not at a review of the pipeline's own
  // files, ready to start.
  await expect(current(page)).toHaveAttribute("data-step-name", "Samplesheet");
  await expect(page).toHaveURL(/\/start$/);
  await page.goto("/pipelines/fanout/1.0/start");
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue("");
});

test("a_check_that_answers_after_a_change_is_not_used", async ({ page }) => {
  let hold: (() => void) | undefined;
  let held = false;
  await page.route("**/api/v1/launches/preview", async (route) => {
    const first = !held;
    held = true;
    const response = await route.fetch();
    if (first) await new Promise<void>((resolve) => (hold = resolve));
    await route.fulfill({ response });
  });
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  await next(page).click();
  await next(page).click();
  await expect.poll(() => hold !== undefined).toBe(true);
  // Changed while the first check is still on its way.
  await page.goBack();
  await field(page, "prefix").getByRole("textbox").fill(`${fixture().s3}bad/prefix.txt`);
  await next(page).click();
  const problems = page.locator('[data-field="problems"]');
  await expect(problems).toContainText("is empty");
  // Only now does the first check answer: all was well with the old files.
  const answered = page.waitForResponse("**/api/v1/launches/preview");
  hold?.();
  await answered;
  await page.waitForTimeout(500);
  await expect(problems).toContainText("is empty");
  await expect(page.locator('[data-field="preview"]')).toHaveCount(0);
  await expect(next(page)).toBeDisabled();
});

test("a_change_takes_the_old_check_away", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  for (let i = 0; i < 3; i++) await next(page).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Start");
  await page.goBack();
  // Checked again, so that there is a check to take away.
  await expect(page.locator('[data-field="preview"]')).toBeVisible();
  await page.goBack();
  await field(page, "prefix").getByRole("textbox").fill(`${fixture().s3}good/prefix.txt`);
  // Straight to Start: the form stops at the review, and checks the new file.
  const checked = page.waitForRequest("**/api/v1/launches/preview");
  await page.evaluate(() => history.go(2));
  expect((await checked).postData()).toContain("good/prefix.txt");
  await expect(current(page)).toHaveAttribute("data-step-name", "Review");
  await expect(page.locator('[data-field="preview"]')).toContainText("good/prefix.txt");
});

test("one_form_starts_one_run_though_a_person_goes_back_meanwhile", async ({ page }) => {
  test.setTimeout(90_000);
  const title = `Once ${Date.now()}`;
  let asked = 0;
  let hold: (() => void) | undefined;
  await page.route("**/api/v1/runs", async (route) => {
    if (route.request().method() === "POST") {
      asked += 1;
      if (asked === 1) await new Promise<void>((resolve) => (hold = resolve));
    }
    await route.continue();
  });
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  for (let i = 0; i < 3; i++) await next(page).click();
  await page.getByLabel("Title").fill(title);
  const start = page.getByRole("button", { name: "Start the run" });
  await start.click();
  await expect.poll(() => hold !== undefined).toBe(true);
  // Back at the review, which checks again while the start is on its way.
  await page.goBack();
  await expect(page.locator('[data-field="preview"]')).toBeVisible();
  await expect(next(page)).toBeDisabled();
  await page.goForward();
  await expect(start).toBeVisible();
  await expect(start).toBeDisabled();
  hold?.();
  await expect(page).toHaveURL(/\/runs\/fanout-\d+$/, { timeout: 45_000 });
  expect(asked).toBe(1);
  const listed = (await runs()) as unknown as { title?: string }[];
  expect(listed.filter((r) => r.title === title)).toHaveLength(1);
});

test("a_form_left_while_its_run_was_starting_says_so", async ({ page }) => {
  let asked = false;
  // Never answered: the page is reloaded first.
  await page.route("**/api/v1/runs", async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    asked = true;
  });
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  await page.reload();
  // Only left half filled in: nothing to warn about.
  await expect(page.locator('[data-field="draft"]')).toBeVisible();
  await expect(page.locator('[data-field="unanswered"]')).toHaveCount(0);
  for (let i = 0; i < 3; i++) await next(page).click();
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect.poll(() => asked).toBe(true);
  await page.reload();
  const warning = page.locator('[data-field="unanswered"]');
  await expect(warning).toContainText("its answer never came");
  await expect(warning.getByRole("link", { name: "Runs" })).toHaveAttribute("href", "/");
  // Also after a change and another look.
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/other.csv`);
  await page.reload();
  await expect(warning).toBeVisible();
});

test("an_open_form_whose_start_got_no_answer_says_its_run_may_have_started", async ({ page }) => {
  let answer = { status: 422, json: { error: "a file changed" } };
  await page.route("**/api/v1/runs", (route) => (route.request().method() === "POST" ? route.fulfill(answer) : route.continue()));
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  for (let i = 0; i < 3; i++) await next(page).click();
  const start = page.getByRole("button", { name: "Start the run" });
  const warning = page.locator('[data-field="unanswered"]');
  // Refused: nothing started, now or after a reload.
  await start.click();
  await expect(page.getByText("a file changed")).toBeVisible();
  await expect(warning).toHaveCount(0);
  await page.reload();
  await expect(page.locator('[data-field="draft"]')).toBeVisible();
  await expect(warning).toHaveCount(0);
  await next(page).click();
  // Lost on the way: elrio may have started it.
  answer = { status: 504, json: { error: "no answer in time" } };
  await start.click();
  await expect(warning).toBeVisible();
  await page.goBack();
  await expect(warning).toBeVisible();
  await page.reload();
  await expect(warning).toBeVisible();
});

test("a_start_refused_after_the_form_was_left_leaves_no_warning", async ({ page }) => {
  let hold: (() => void) | undefined;
  await page.route("**/api/v1/runs", async (route) => {
    if (route.request().method() !== "POST") return route.continue();
    await new Promise<void>((resolve) => (hold = resolve));
    return route.fulfill({ status: 422, json: { error: "a file changed" } });
  });
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  for (let i = 0; i < 3; i++) await next(page).click();
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect.poll(() => hold !== undefined).toBe(true);
  await page.locator("nav:visible").getByRole("link", { name: "Projects" }).click();
  await expect(page.locator('[data-project="ATLAS"]')).toBeVisible();
  const answered = page.waitForResponse((r) => r.request().method() === "POST" && r.url().endsWith("/api/v1/runs"));
  hold?.();
  await answered;
  await page.waitForTimeout(300);
  await page.goto("/pipelines/fanout/1.0/start");
  await expect(page.locator('[data-field="draft"]')).toBeVisible();
  await expect(page.locator('[data-field="unanswered"]')).toHaveCount(0);
});

test("an_address_opens_no_step_after_one_that_is_not_complete", async ({ page }) => {
  // Its file must be given, so there is nothing to review yet.
  await page.goto("/pipelines/gated/1.0/start");
  await field(page, "data").getByRole("textbox").fill("not in S3");
  for (const step of ["review", "start"]) {
    await page.goto(`/pipelines/gated/1.0/start?step=${step}`);
    await expect(field(page, "data").getByRole("textbox")).toHaveValue("not in S3");
    await expect(current(page)).toHaveAttribute("data-step-name", "Inputs");
    await expect(page).toHaveURL(/\/start$/);
  }
});

test("each_version_of_a_pipeline_has_a_form_of_its_own", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0/start");
  await useFile(page, "samplesheet", "s3://lab/for-1.0.csv");
  await page.goto("/pipelines/fanout/2.0/start");
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue("");
  await expect(page.locator('[data-field="draft"]')).toHaveCount(0);
  await page.goto("/pipelines/fanout/1.0/start");
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue("s3://lab/for-1.0.csv");
});

test("two_people_in_one_tab_never_see_each_others_form", async ({ page }) => {
  const start = `${fixture().url_logins}/pipelines/fanout/1.0/start`;
  await signIn(page, "/pipelines/fanout/1.0/start", "priya@example.com");
  await useFile(page, "samplesheet", "s3://lab/priya.csv");
  // Priya's login ends without signing out, as when it is too old.
  await page.context().clearCookies();
  await signIn(page, "/pipelines/fanout/1.0/start", "sam@example.com");
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue("");
  await expect(page.locator('[data-field="draft"]')).toHaveCount(0);
  await page.context().clearCookies();
  await signIn(page, "/pipelines", "priya@example.com");
  await page.goto(start);
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue("s3://lab/priya.csv");
});

test("signing_out_empties_the_forms_in_every_tab", async ({ page, context }) => {
  await signIn(page, "/pipelines/fanout/1.0/start", "priya@example.com");
  await useFile(page, "samplesheet", "s3://lab/priya.csv");
  const kept = () => page.evaluate(() => JSON.stringify({ ...sessionStorage }));
  expect(await kept()).toContain("priya.csv");
  const other = await context.newPage();
  await other.goto(`${fixture().url_logins}/runs`);
  await other.locator("nav:visible").getByRole("button", { name: "Sign out" }).click();
  await expect(other.getByRole("heading", { name: "Stand-in sign-in" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Stand-in sign-in" })).toBeVisible();
  await page.goto(`${fixture().url_logins}/sign-in`);
  expect(await kept()).not.toContain("priya.csv");
});

test("the_form_waits_until_it_knows_whose_it_is", async ({ page }) => {
  await signIn(page, "/", "priya@example.com");
  let away = true;
  await page.route("**/api/v1/permissions", (route) =>
    away ? route.fulfill({ status: 503, json: { error: "the database is away" } }) : route.continue(),
  );
  await page.goto(`${fixture().url_logins}/pipelines/fanout/1.0/start`);
  await expect(page.getByText("This page can't tell who you are just now")).toBeVisible();
  // Nothing can be filled in that would be lost when the answer comes.
  await expect(field(page, "samplesheet")).toHaveCount(0);
  away = false;
  await expect(field(page, "samplesheet")).toBeVisible({ timeout: 10_000 });
});

test("a_form_that_opened_empty_is_not_called_a_copy_later", async ({ page }) => {
  const s3 = fixture().s3;
  const run = fixture().runs.fanout;
  let broken = true;
  await page.route(`**/api/v1/runs/${run}`, async (route) => {
    if (broken) return route.fulfill({ status: 500, json: { error: "oops" } });
    const response = await route.fetch();
    const view = (await response.json()) as object;
    return route.fulfill({ response, json: { ...view, samplesheets: { samples: `${s3}good/samples.csv` }, sources: [] } });
  });
  await page.goto(`/pipelines/fanout/1.0/start?like=${run}`);
  await expect(page.getByText("The form is empty, because the run to copy could not be read")).toBeVisible();
  await next(page).click();
  await field(page, "prefix").getByRole("textbox").fill(`${s3}good/prefix.txt`);
  broken = false;
  await page.goto(`/pipelines/fanout/1.0/start?like=${run}`);
  await expect(page.locator('[data-field="like"]')).toBeVisible();
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue(`${s3}good/samples.csv`);
});

test("rows_that_arrive_after_a_file_was_chosen_are_not_used", async ({ page }) => {
  let hold: (() => void) | undefined;
  await page.route("**/api/v1/tables/from-folder**", async (route) => {
    await new Promise<void>((resolve) => (hold = resolve));
    await route.continue();
  });
  await page.goto("/pipelines/fanout/1.0/start");
  await build(page, `${fixture().s3}fastq/`);
  await expect.poll(() => hold !== undefined).toBe(true);
  await useFile(page, "samplesheet", `${fixture().s3}good/samples.csv`);
  const answered = page.waitForResponse("**/api/v1/tables/from-folder**");
  hold?.();
  await answered;
  await page.waitForTimeout(500);
  await expect(field(page, "samplesheet").getByRole("radio", { name: "Use a CSV file" })).toBeChecked();
  await expect(field(page, "samplesheet").getByRole("textbox")).toHaveValue(`${fixture().s3}good/samples.csv`);
});

test("the_form_says_which_columns_a_samplesheet_has", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0/start");
  const sheet = field(page, "samplesheet");
  await expect(page.getByText("A table with a row for each sample.")).toBeVisible();
  await expect(sheet.locator("[data-column]")).toHaveText([
    /^sample: a name for the row/,
    "reads: a file: its path, whole or from the samplesheet's folder, or its s3:// address",
    /^mode: /,
  ]);
  // Built from a folder, the rows have the columns already.
  await sheet.getByRole("radio", { name: "Build it from a folder of FASTQ files" }).check();
  await expect(sheet.locator("[data-column]")).toHaveCount(0);
});
