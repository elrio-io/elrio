import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";
import { fixture } from "./fixture";

test("a_result_is_traced_back_to_its_source", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.ok}`);
  // A step's results are inside its row: open it first.
  await page.locator('[data-step="count"] > button[aria-expanded]').click();
  await page.locator('[data-step="count"] a', { hasText: "out" }).click();
  await expect(page).toHaveURL(/\/files\/[0-9a-f]{64}$/);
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
    expect(href).toMatch(/^\/files\/[0-9a-f]{64}$/);
    await page.goto(href ?? "");
  }
  expect(chain).toEqual(["count", "transform", "repeat", "source"]);
});

test("a_downloaded_result_matches_the_stored_file", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.ok}`);
  // A step's results are inside its row: open it first.
  await page.locator('[data-step="count"] > button[aria-expanded]').click();
  await page.locator('[data-step="count"] a', { hasText: "out" }).click();
  const digest = page.url().split("/").at(-1) ?? "";
  // The file's start is shown in the page.
  await expect(page.locator('[data-field="text"]')).toContainText(/\d+ \d+ \d+/);
  const [download] = await Promise.all([page.waitForEvent("download"), page.locator('[data-field="download"]').click()]);
  const saved = readFileSync(await download.path());
  const stored = Buffer.from(await (await fetch(`${fixture().url}/api/v1/files/${digest}`)).arrayBuffer());
  expect(saved.equals(stored)).toBe(true);
});
