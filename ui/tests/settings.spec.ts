// A pipeline's settings (ARCHITECTURE.md §4.6) in the web UI: chosen in the
// launch form, listed on the run's page, and compared.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { noBrowserErrors } from "./fixture";

const field = (page: Page, option: string) => page.locator(`[data-option="${option}"]`);
const current = (page: Page) => page.locator('[data-field="steps"] [aria-current="step"]');
const next = (page: Page) => page.locator('[data-field="wizard-buttons"]').getByRole("button", { name: /^(Next|Check)/ });

async function settings(page: Page) {
  await page.goto("/pipelines/shout/1.0/start");
  await next(page).click();
  await expect(current(page)).toHaveAttribute("data-step-name", "Settings");
}

/** From the review to the run's page, once it has finished. */
async function start(page: Page): Promise<string> {
  await next(page).click();
  await page.getByRole("button", { name: "Start the run" }).click();
  await expect(page).toHaveURL(/\/runs\/shout-\d+$/, { timeout: 45_000 });
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded", { timeout: 60_000 });
  return new URL(page.url()).pathname;
}

test("settings_are_filled_in_with_the_pipelines_own_and_checked_before_the_review", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await settings(page);
  await expect(field(page, "loud").getByRole("switch")).toBeChecked();
  await expect(field(page, "loud")).toContainText("Use capitals.");
  await expect(field(page, "times").getByRole("textbox")).toHaveValue("1");
  await expect(field(page, "times")).toContainText("A whole number from 1 to 9. The pipeline's own: 1.");
  await expect(field(page, "style").getByRole("combobox")).toHaveValue("plain");
  await expect(field(page, "group")).toContainText("Required.");
  expect((await new AxeBuilder({ page }).analyze()).violations).toEqual([]);

  await field(page, "times").getByRole("textbox").fill("12");
  await next(page).click();
  await expect(field(page, "times").getByRole("alert")).toHaveText("times must be a whole number from 1 to 9");
  await expect(field(page, "group").getByRole("alert")).toHaveText("group must be chosen");
  // What only elrio can tell leads back here from the review.
  await field(page, "times").getByRole("textbox").fill("3");
  await field(page, "group").getByRole("textbox").fill("-o lab");
  await next(page).click();
  const problems = page.locator('[data-field="problems"]');
  await expect(problems).toContainText('group can\'t be "-o lab"');
  await problems.getByRole("button", { name: "Fix in Settings" }).click();
  await expect(field(page, "times").getByRole("textbox")).toHaveValue("3");
  // Chromium logs the 422 answer of the check as an error.
  expect(errors.filter((e) => !e.includes("422"))).toEqual([]);
});

test("a_run_shows_its_settings_and_what_they_left_out_and_is_compared_by_them", async ({ page }) => {
  test.setTimeout(150_000);
  await settings(page);
  await field(page, "group").getByRole("textbox").fill("R&D #3");
  await next(page).click();
  const preview = page.locator('[data-field="preview"]');
  await expect(preview).toContainText("upper runs once");
  await expect(preview.locator("[data-left-out]")).toHaveText(["signed is left out: it needs note, which was not given"]);
  const first = await start(page);
  await expect(page.locator('[data-field="left-out"]')).toHaveText("signed was left out: it needs note, which was not given");

  await settings(page);
  await field(page, "loud").getByRole("switch").uncheck();
  await field(page, "times").getByRole("textbox").fill("3");
  await field(page, "group").getByRole("textbox").fill("R&D #3");
  await expect(field(page, "extra")).toContainText("Options for a program, such as --name 3. The pipeline's own: nothing.");
  await field(page, "extra").getByRole("textbox").fill("--for 'a  b'");
  await next(page).click();
  await expect(preview.locator('[data-left-out="upper"]')).toHaveText("upper is left out: loud is no");
  await expect(page.getByText("extra --for 'a  b' (the pipeline's own is nothing); group R&D #3; loud no (the pipeline's own is yes); style plain; times 3 (the pipeline's own is 1)")).toBeVisible();
  await next(page).click();
  await expect(page.locator('[data-field="start-line"]')).toContainText("with extra --for 'a  b', group R&D #3, loud no, times 3, reading 1 file");
  await page.getByRole("button", { name: "Back" }).click();
  await expect(preview).toBeVisible();
  const second = await start(page);

  await expect(page.locator('[data-field="left-out"]')).toContainText("upper was left out: loud is no");
  await page.goto(`${second}?tab=inputs`);
  const chosen = page.locator('[data-field="chosen"]');
  await expect(chosen.locator('[data-setting="loud"]')).toHaveText("no changed from yes");
  await expect(chosen.locator('[data-setting="style"]')).toHaveText("plain");
  await expect(chosen.locator('[data-setting="group"]')).toHaveText("R&D #3 chosen for this run");

  // The step got the text whole, and each option as a word of its own.
  await page.goto(`${second}?tab=results`);
  await page.getByRole("link", { name: "out.txt" }).first().click();
  await expect(page.locator('[data-field="text"]')).toContainText("plain R&D #3 --for a  b");

  await page.goto(`${first}/compare/${second.split("/").pop()}`);
  const loud = page.locator('[data-pair="setting:loud"]');
  await expect(loud.locator('[data-side="a"]')).toHaveText("yes");
  await expect(loud.locator('[data-side="b"]')).toHaveText("no");
  await expect(page.locator('[data-pair="setting:style"]')).toHaveCount(0);

  // Run again starts from the same choices.
  await page.goto(second);
  await page.getByRole("link", { name: "Run again" }).click();
  await next(page).click();
  await expect(field(page, "loud").getByRole("switch")).not.toBeChecked();
  await expect(field(page, "times").getByRole("textbox")).toHaveValue("3");
  await expect(field(page, "group").getByRole("textbox")).toHaveValue("R&D #3");
});

test("a_pipelines_page_says_what_can_be_chosen_and_which_steps_depend_on_it", async ({ page }) => {
  await page.goto("/pipelines/shout/1.0");
  const needs = page.locator('[data-field="needs"]');
  await expect(needs.locator('[data-setting="times"]')).toContainText("A whole number from 1 to 9. It is 1 unless you change it.");
  await expect(needs.locator('[data-setting="group"]')).toContainText("Who it is for. Text. You choose it for each run.");
  await expect(needs.locator('[data-need="note"]')).toContainText("A run may go without it.");
  await expect(page.locator('[data-node="steps.upper"]')).toContainText("if loud is yes");
  await page.locator('[data-node="steps.upper"]').click();
  await expect(page.locator('[data-field="only-if"]')).toHaveText("Runs only if loud is yes.");
});
