// Every page, opened from its own address: no browser errors, the
// accessibility checks, light and dark, and no sideways scrolling on a phone.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { fixture, noBrowserErrors } from "./fixture";

async function pages(): Promise<[string, string][]> {
  const f = fixture();
  const view = (await (await fetch(`${f.url}/api/v1/runs/${f.runs.ok}`)).json()) as {
    steps: Record<string, { outputs: { digest: string }[] }>;
  };
  const file = view.steps["count"]?.outputs[0]?.digest ?? "";
  return [
    ["runs", "/"],
    ["a run", `/runs/${f.runs.ok}`],
    ["a failed run", `/runs/${f.runs.failed}`],
    ["a lost run", `/runs/${f.runs.lost}`],
    ["a fanned-out run", `/runs/${f.runs.fanout}`],
    ["a step", `/runs/${f.runs.ok}/steps/repeat`],
    ["a sample's step", `/runs/${f.runs.fanout}/steps/count/alpha`],
    ["a file", `/files/${file}`],
    ["pipelines", "/pipelines"],
    ["a pipeline", "/pipelines/fanout/1.0"],
    ["a pipeline with a decision", "/pipelines/gated/1.0"],
    ["a launch form", "/pipelines/fanout/1.0/start"],
    ["the style guide", "/style"],
    ["a run of 96 samples", `/runs/${f.runs.wide_ok}`],
    ["a run of 96 samples with 3 failed", `/runs/${f.runs.wide_failed}`],
    ["a failed task", `/runs/${f.runs.wide_failed}/steps/quant/SRX1603405_heart_rep2`],
    ["a pipeline of 96 samples", "/pipelines/wide/1.0"],
    ["analyses", "/analyses"],
    ["an analysis", "/analyses/1"],
    ["accounts", "/accounts"],
    ["agents", "/agents"],
    ["requests", "/requests"],
  ];
}

async function settle(page: Page) {
  await expect(page.getByText("Loading…")).toHaveCount(0, { timeout: 15_000 });
}

test("every_page_opens_from_its_own_address_with_no_errors_and_passes_the_accessibility_checks", async ({ page }) => {
  test.setTimeout(120_000);
  for (const [name, path] of await pages()) {
    const errors = noBrowserErrors(page);
    await page.goto(path);
    await settle(page);
    const results = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21aa"]).analyze();
    expect(
      results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`),
      name,
    ).toEqual([]);
    expect(errors, name).toEqual([]);
  }
});

test("every_page_follows_light_and_dark", async ({ page }) => {
  test.setTimeout(120_000);
  for (const [name, path] of await pages()) {
    for (const scheme of ["light", "dark"] as const) {
      await page.emulateMedia({ colorScheme: scheme });
      await page.goto(path);
      await settle(page);
      const bg = await page.evaluate(() => getComputedStyle(document.body).backgroundColor);
      expect(bg, `${name} in ${scheme}`).toBe(scheme === "light" ? "rgb(247, 248, 250)" : "rgb(18, 20, 23)");
      const results = await new AxeBuilder({ page }).withTags(["wcag2aa"]).withRules(["color-contrast"]).analyze();
      expect(results.violations.map((v) => v.nodes.map((n) => n.target.join(" ")).join(", ")), `${name} in ${scheme}`).toEqual([]);
    }
  }
});

test("no_page_scrolls_sideways_on_a_phone", async ({ page }) => {
  test.setTimeout(120_000);
  await page.setViewportSize({ width: 390, height: 844 });
  for (const [name, path] of await pages()) {
    await page.goto(path);
    await settle(page);
    const wide = await page.evaluate(() => document.documentElement.scrollWidth);
    expect(wide, name).toBeLessThanOrEqual(390);
  }
});

test("no_page_makes_the_window_scroll_on_a_laptop", async ({ page }) => {
  test.setTimeout(120_000);
  await page.setViewportSize({ width: 1280, height: 800 });
  for (const [name, path] of await pages()) {
    await page.goto(path);
    await settle(page);
    const tall = await page.evaluate(() => document.documentElement.scrollHeight);
    expect(tall, name).toBeLessThanOrEqual(800);
  }
});

test("a_pages_header_stays_in_view_while_its_content_scrolls", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/style");
  await settle(page);
  const main = page.locator("main");
  await main.evaluate((el) => el.scrollTo(0, el.scrollHeight));
  const header = await page.locator('[data-component="PageHeader"]').boundingBox();
  expect(header?.y ?? -1).toBeGreaterThanOrEqual(0);
  expect(header?.y ?? 999).toBeLessThan(40);
  await expect(page.getByRole("heading", { level: 1 })).toBeInViewport();
});
