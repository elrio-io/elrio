// The /style page's look, compared with screenshots taken on Linux, so
// that a building block's look changes only on purpose
// (ui/STYLE.md, rule 3). Run in CI, or on Linux, with
// `pnpm --filter ui test:screenshots`.
import { expect, test } from "@playwright/test";

for (const scheme of ["light", "dark"] as const) {
  test(`the_style_guide_looks_as_it_did_in_${scheme}`, async ({ page }) => {
    // The window never scrolls (pages scroll inside), so make it tall
    // enough to hold the whole page.
    await page.setViewportSize({ width: 1280, height: 4200 });
    await page.emulateMedia({ colorScheme: scheme, reducedMotion: "reduce" });
    await page.goto("/style");
    await page.evaluate(() => document.fonts.ready);
    await expect(page).toHaveScreenshot(`style-${scheme}.png`, { fullPage: true, maxDiffPixelRatio: 0.002 });
  });
}
