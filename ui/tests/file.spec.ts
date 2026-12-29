import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";
import { fixture } from "./fixture";

test("a_result_is_traced_back_to_its_source", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.ok}`);
  // A step's results are inside its row: open it first.
  await page.locator('[data-step="count"] > button[aria-expanded]').click();
  await page.locator('[data-step="count"] a', { hasText: "counts.txt" }).click();
  await expect(page).toHaveURL(/\/files\/[0-9a-f]{64}\?run=toy-draft-1&step=count$/);
  await expect(page.locator(`[data-made-by="${fixture().runs.ok}"]`)).toHaveText(fixture().numbers.ok ?? "");
  const chain: string[] = [];
  for (;;) {
    const producer = page.locator('[data-field="producer-step"]');
    const source = page.locator('[data-field="source"]');
    await expect(producer.or(source).first()).toBeVisible();
    if (await source.isVisible()) {
      chain.push("source");
      break;
    }
    chain.push(await producer.first().innerText());
    // Follow the first input to its own page.
    const href = await page.locator('[data-field="input"] a').first().getAttribute("href");
    expect(href).toMatch(/^\/files\/[0-9a-f]{64}\?run=[a-z0-9-]+$/);
    await page.goto(href ?? "");
  }
  expect(chain).toEqual(["count", "transform", "repeat", "source"]);
});

test("a_downloaded_result_matches_the_stored_file", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.ok}`);
  // A step's results are inside its row: open it first.
  await page.locator('[data-step="count"] > button[aria-expanded]').click();
  await page.locator('[data-step="count"] a', { hasText: "counts.txt" }).click();
  const digest = new URL(page.url()).pathname.split("/").at(-1) ?? "";
  // The file's start is shown in the page.
  await expect(page.locator('[data-field="text"]')).toContainText(/\d+ \d+ \d+/);
  const [download] = await Promise.all([page.waitForEvent("download"), page.locator('[data-field="download"]').click()]);
  const saved = readFileSync(await download.path());
  const stored = Buffer.from(await (await fetch(`${fixture().url}/api/v1/files/${digest}`)).arrayBuffer());
  expect(saved.equals(stored)).toBe(true);
});

test("a_file_that_only_unwanted_runs_made_says_so_at_the_top", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.ok}`);
  await page.locator('[data-step="count"] > button[aria-expanded]').click();
  const file = (await page.locator('[data-step="count"] a', { hasText: "counts.txt" }).getAttribute("href")) ?? "";
  // Several runs of the fixture made these same bytes, so their verdicts are
  // made up here: rejected all, or all but the last.
  let spared = 0;
  await page.route("**/provenance*", async (route) => {
    const response = await route.fetch();
    const got = (await response.json()) as { producers: object[] };
    const verdict = { type: "rejected", reason: "wrong annotation" };
    const [first] = got.producers;
    const producers = [first, { ...first, run_id: "01K00000000000000000000000", run_number: "TOY-99" }];
    await route.fulfill({ response, json: { ...got, producers: producers.map((p, i) => ({ ...p, run_verdict: i < producers.length - spared ? verdict : null })) } });
  });
  const said = page.getByText(/^The run that made this file, .+, was rejected: wrong annotation$/);
  await page.goto(file);
  await expect(said).toBeVisible();
  // An accepted or unjudged run made it too: the file is fine.
  spared = 1;
  await page.reload();
  await expect(page.locator('[data-field="producer"]')).toHaveCount(2);
  await expect(said).toHaveCount(0);
});
