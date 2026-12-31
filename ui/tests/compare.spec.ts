// The page that compares two runs, step by step (ARCHITECTURE.md §16.6).
import { expect, test, type Page } from "@playwright/test";
import AxeBuilder from "@axe-core/playwright";
import type { RunComparison, RunView, StepComparison } from "../src/api/types";
import { fixture, noBrowserErrors, runAt, runMenu } from "./fixture";

/** Changes elrio's real answers, for a pair of runs that the tests have not. */
async function answers(page: Page, change: { compared?: (c: RunComparison) => void; run?: (v: RunView) => void }) {
  await page.route(/\/api\/v1\/runs\/[^/?]+(\/compare\/[^/?]+)?$/, async (route) => {
    const response = await route.fetch();
    const body: unknown = await response.json();
    if (route.request().url().includes("/compare/")) change.compared?.(body as RunComparison);
    else change.run?.(body as RunView);
    await route.fulfill({ response, json: body });
  });
}
const step = (c: RunComparison, name: string): StepComparison => {
  const s = c.steps[name];
  if (!s) throw new Error(`no step ${name} in the comparison`);
  return s;
};
/** Gives a step other files in the second run. */
const otherFiles = (s: StepComparison) => {
  for (const o of Object.values(s.outputs)) Object.assign(o, { b: "ab".repeat(32), same: false });
};

test("a_run_is_compared_with_another_that_is_chosen_from_a_list", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto(`/runs/${runAt("wide_ok")}`);
  await runMenu(page);
  await page.getByRole("button", { name: "Compare with another run" }).click();
  await expect(page).toHaveURL(new RegExp(`/runs/${runAt("wide_ok")}/compare$`));
  // Only runs of the same pipeline, and not the run itself.
  const first = page.locator(`[data-run="${fixture().runs.wide_ok}"]`);
  await expect(first).toContainText("The run you chose first");
  await expect(first.getByRole("link")).toHaveCount(0);
  await expect(page.locator(`[data-run="${fixture().runs.ok}"]`)).toHaveCount(0);
  await page.locator(`[data-run="${fixture().runs.wide_failed}"]`).getByRole("link").first().click();
  await expect(page).toHaveURL(new RegExp(`/runs/${runAt("wide_ok")}/compare/${runAt("wide_failed")}$`));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(`${fixture().numbers.wide_ok} and ${fixture().numbers.wide_failed}`);
  expect(errors).toEqual([]);
});

test("a_comparison_says_which_steps_did_not_finish_and_where", async ({ page }) => {
  await page.goto(`/runs/${runAt("wide_ok")}/compare/${runAt("wide_failed")}`);
  const [a, b] = [fixture().numbers.wide_ok, fixture().numbers.wide_failed];
  await expect(page.locator('[data-field="outcome"]')).toContainText("No files differ in what finished in both runs");
  await expect(page.locator('[data-field="outcome"]')).toContainText("Not finished in both runs: quant and merge.");
  await expect(page.locator('[data-pair="state"] [data-side="a"]')).toHaveText("Succeeded");
  await expect(page.locator('[data-pair="state"] [data-side="b"]')).toHaveText("Failed");
  // They read different samplesheets, though the pipeline is the same.
  await expect(page.locator('[data-pair="samplesheet:samples"]')).toContainText("wide-failed/samples.csv");
  await expect(page.locator('[data-pair="pipeline-files"]')).toHaveCount(0);
  await expect(page.locator('[data-step="trim"]')).toHaveAttribute("data-status", "same");
  await expect(page.locator('[data-step="trim"] [data-field="rows"]')).toHaveText("96 of 96 rows the same");
  const quant = page.locator('[data-step="quant"]');
  await expect(quant.locator('[data-field="why"]')).toHaveText(`Finished in ${a}, failed in ${b}.`);
  await expect(quant.locator('[data-field="rows"]')).toHaveText("93 of 96 rows the same");
  await quant.getByText("3 rows not the same").click();
  await expect(quant.locator("[data-task]")).toHaveCount(3);
  await expect(page.locator('[data-step="merge"] [data-field="why"]')).toHaveText(`Finished in ${a}, did not run in ${b}.`);
});

test("a_comparison_says_why_files_differ_and_leads_to_both", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const [a, b] = [runAt("ok"), runAt("failed")];
  await page.goto(`/runs/${a}/compare/${b}`);
  await expect(page.locator('[data-field="outcome"]')).toContainText("2 of 3 steps made different files: repeat and transform");
  // The first step's own setting changed, and the next only read its result.
  await expect(page.locator('[data-pair="repeat.times"]')).toContainText("Setting times of repeat");
  await expect(page.locator('[data-step="repeat"]')).toContainText("Its setting times changed");
  const transform = page.locator('[data-step="transform"]');
  await expect(transform.locator('[data-field="why"]')).toHaveText("It read different results of repeat.");
  const files = transform.locator("[data-output]").getByRole("link");
  await expect(files).toHaveCount(2);
  const [one, two] = await files.evaluateAll((all) => all.map((l) => l.getAttribute("href")));
  expect(one).not.toEqual(two);
  await files.last().click();
  await expect(page).toHaveURL(new RegExp(`run=${b}&step=transform$`));
  await expect(page.getByRole("heading", { level: 1 })).toContainText("transformed.txt");
  expect(errors).toEqual([]);
});

test("a_run_compared_with_itself_is_the_same", async ({ page }) => {
  await page.goto(`/runs/${runAt("ok")}/compare/${runAt("ok")}`);
  await expect(page.locator('[data-field="outcome"]')).toHaveText("Both runs made the same files in every step");
  await expect(page.locator('[data-field="same-inputs"]')).toBeVisible();
});

test("a_comparison_with_a_run_that_is_not_there_says_which", async ({ page }) => {
  await page.goto(`/runs/${runAt("ok")}/compare/nothing-9`);
  await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
  await expect(page.locator("main")).toContainText("nothing-9");
});

test("a_comparison_fits_a_phone_and_can_be_read_aloud", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto(`/runs/${runAt("ok")}/compare/${runAt("failed")}`);
  await expect(page.locator('[data-step="transform"]')).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);
});

test("a_step_with_an_unfinished_row_still_says_that_its_other_rows_differ", async ({ page }) => {
  await answers(page, {
    compared: (c) => {
      const row = Object.entries(c.steps).find(([name, s]) => name.startsWith("quant[") && s.status === "same");
      if (!row) throw new Error("no finished row");
      Object.assign(row[1], { status: "differs", changes: [{ type: "command" }] });
      otherFiles(row[1]);
    },
  });
  await page.goto(`/runs/${runAt("wide_ok")}/compare/${runAt("wide_failed")}`);
  const outcome = page.locator('[data-field="outcome"]');
  await expect(outcome).toContainText("1 of 3 steps made different files: quant");
  await expect(outcome).toContainText("Not finished in both runs: quant and merge.");
  await expect(page.locator('[data-step="quant"]')).toContainText("4 rows not the same");
});

test("a_step_that_gives_other_files_each_time_is_not_the_same", async ({ page }) => {
  await answers(page, {
    compared: (c) => {
      const s = step(c, "count");
      Object.assign(s, { status: "differs_though_nothing_changed" });
      otherFiles(s);
    },
  });
  await page.goto(`/runs/${runAt("ok")}/compare/${runAt("reused")}`);
  await expect(page.locator('[data-field="outcome"]')).toHaveText("1 of 3 steps made different files: count");
  const count = page.locator('[data-step="count"]');
  await expect(count).toContainText("Doesn't repeat");
  await expect(count.locator('[data-field="why"]')).toHaveText("Nothing about it changed, so its tool gives other files each time.");
  await expect(count.locator("[data-output]").getByRole("link")).toHaveCount(2);
});

test("a_row_that_gives_other_files_each_time_is_not_counted_as_the_same", async ({ page }) => {
  await answers(page, {
    compared: (c) => {
      const [row] = Object.entries(c.steps).filter(([name]) => name.startsWith("trim["));
      if (!row) throw new Error("no row of trim");
      Object.assign(row[1], { status: "differs_though_nothing_changed" });
      otherFiles(row[1]);
    },
  });
  await page.goto(`/runs/${runAt("wide_ok")}/compare/${runAt("wide_failed")}`);
  await expect(page.locator('[data-step="trim"] [data-field="rows"]')).toHaveText("95 of 96 rows the same");
});

test("a_step_in_only_one_run_made_no_different_files_but_the_runs_are_not_the_same", async ({ page }) => {
  await answers(page, { compared: (c) => Object.assign(step(c, "count"), { status: "only_in_a", b_state: undefined, outputs: {} }) });
  await page.goto(`/runs/${runAt("ok")}/compare/${runAt("reused")}`);
  const outcome = page.locator('[data-field="outcome"]');
  await expect(outcome).toContainText("No files differ in what finished in both runs");
  await expect(outcome).toContainText("In only one of the runs, or with rows that are: count.");
  await expect(page.locator('[data-step="count"] [data-field="why"]')).toHaveText(`Only in ${fixture().numbers.ok}.`);
});

test("steps_that_a_run_never_came_to_are_not_passed_over", async ({ page }) => {
  await answers(page, { compared: (c) => Object.assign(c, { steps: {}, may_have_more: [c.b] }) });
  await page.goto(`/runs/${runAt("ok")}/compare/${runAt("failed")}`);
  const outcome = page.locator('[data-field="outcome"]');
  await expect(outcome).toContainText("No step finished in both runs, so there is nothing to compare");
  await expect(outcome).toContainText(`${fixture().numbers.failed} did not get to every step`);
});

test("an_input_file_that_changed_is_among_what_went_in", async ({ page }) => {
  await answers(page, {
    run: (v) => {
      const words = v.sources?.find((s) => s.name === "words");
      if (words && v.run_id === fixture().runs.failed) words.digest = "cd".repeat(32);
    },
  });
  await page.goto(`/runs/${runAt("ok")}/compare/${runAt("failed")}`);
  const words = page.locator('[data-pair="words"]');
  await expect(words.locator('[data-side="a"] a')).toContainText("ok/data/words.txt");
  await expect(words.locator('[data-side="b"] a')).toHaveAttribute("href", new RegExp("cd".repeat(32)));
});

test("a_samplesheet_edited_in_place_is_not_said_to_be_the_same", async ({ page }) => {
  await answers(page, {
    compared: (c) => {
      // Such an edit nearly always changes a step too.
      const [first] = Object.values(c.steps);
      if (first) Object.assign(first, { status: "differs", changes: [{ type: "command" }] });
    },
    run: (v) => (v.samplesheets = { samples: "/data/samples.csv" }),
  });
  await page.goto(`/runs/${runAt("wide_ok")}/compare/${runAt("wide_failed")}`);
  await expect(page.locator('[data-field="not-compared"]')).toHaveText("elrio doesn't compare the rows of samplesheets, so they may differ too: samples.");
  await expect(page.locator('[data-field="same-inputs"]')).toHaveCount(0);
  await expect(page.locator('[data-field="no-difference-found"]')).toHaveText("elrio found no input file that differs. What changed in the steps is below.");
  await expect(page.locator("main")).not.toContainText("The same files went into both");
});

test("a_setting_that_made_a_step_fail_is_shown", async ({ page }) => {
  await answers(page, { compared: (c) => (step(c, "count").changes = [{ type: "param", name: "mode", a: "words", b: "sideways" }]) });
  await page.goto(`/runs/${runAt("ok")}/compare/${runAt("failed")}`);
  const [a, b] = [fixture().numbers.ok, fixture().numbers.failed];
  await expect(page.locator('[data-step="count"] [data-field="why"]')).toHaveText([`Finished in ${a}, failed in ${b}.`, "Its setting mode changed (words → sideways)."]);
  await expect(page.locator('[data-pair="count.mode"]')).toContainText("sideways");
});
