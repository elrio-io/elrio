// The page that compares two runs, step by step (ARCHITECTURE.md §16.6).
import { expect, test } from "@playwright/test";
import AxeBuilder from "@axe-core/playwright";
import { fixture, noBrowserErrors, runAt, runMenu } from "./fixture";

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
  await expect(page.locator('[data-field="outcome"]')).toContainText("No files differ, but quant and merge did not finish in both runs");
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
