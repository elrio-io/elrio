import { expect, test } from "@playwright/test";
import { noBrowserErrors } from "./fixture";

test("the interface opens with no browser errors", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/");
  await expect(page.getByRole("link", { name: "elrio" })).toBeVisible();
  expect(errors).toEqual([]);
});
