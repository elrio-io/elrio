// The style guide (ui/STYLE.md): every building block is on
// the /style page and passes the accessibility checks in light and dark,
// no page or component writes a colour or size of its own, and the fonts
// come from elrio itself.
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";
import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";
import { noBrowserErrors } from "./fixture";

const SRC = join(import.meta.dirname, "../src");

function files(dir: string): string[] {
  return readdirSync(dir).flatMap((f) => {
    const p = join(dir, f);
    return statSync(p).isDirectory() ? files(p) : [p];
  });
}

const blocks = readdirSync(join(SRC, "components/ui"))
  .filter((f) => f.endsWith(".tsx"))
  .map((f) => f.replace(/\.tsx$/, ""));

test("the_style_guide_shows_every_building_block_in_light_and_dark", async ({ page }) => {
  expect(blocks.length).toBeGreaterThanOrEqual(12);
  for (const scheme of ["light", "dark"] as const) {
    const errors = noBrowserErrors(page);
    await page.emulateMedia({ colorScheme: scheme });
    await page.goto("/style");
    for (const b of blocks) {
      await expect(page.locator(`[data-component="${b}"]`).first(), `${b} in ${scheme}`).toBeVisible();
    }
    const results = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21aa"]).analyze();
    expect(
      results.violations.map((v) => `${v.id}: ${v.nodes.map((n) => n.target.join(" ")).join(", ")}`),
      scheme,
    ).toEqual([]);
    expect(errors, scheme).toEqual([]);
  }
});

test("no_page_uses_a_raw_colour_or_a_one_off_size", () => {
  const found: string[] = [];
  for (const f of files(SRC)) {
    if (!/\.(tsx?|css)$/.test(f) || f.endsWith("index.css") || f.endsWith("types.ts")) continue;
    readFileSync(f, "utf8")
      .split("\n")
      .forEach((line, i) => {
        const raw = /#[0-9a-fA-F]{3,8}\b|\brgba?\(|\bhsla?\(/.exec(line);
        const arbitrary = /\b[a-z][\w-]*-\[[^\]]+\]/.exec(line);
        const hit = raw ?? arbitrary;
        if (hit) found.push(`${f.slice(SRC.length + 1)}:${i + 1}: ${hit[0]}`);
      });
  }
  expect(found, "use a token from index.css instead (ui/STYLE.md)").toEqual([]);
});

test("the_fonts_come_from_elrio_itself", async ({ page, baseURL }) => {
  const elsewhere: string[] = [];
  page.on("request", (r) => {
    if (!r.url().startsWith(baseURL ?? "") && !r.url().startsWith("data:")) elsewhere.push(r.url());
  });
  await page.goto("/style");
  await page.evaluate(() => document.fonts.ready);
  // `document.fonts.check` is true for a font nobody defined, so look for
  // each face itself, loaded.
  const loaded = await page.evaluate(() => {
    const faces = [...document.fonts];
    const has = (family: string) => faces.some((f) => f.family.replace(/"/g, "") === family && f.status === "loaded");
    return { sans: has("Inter Variable"), mono: has("JetBrains Mono Variable") };
  });
  expect(loaded).toEqual({ sans: true, mono: true });
  expect(elsewhere).toEqual([]);
});

test("every_control_shows_the_pointing_hand", async ({ page }) => {
  // Buttons, menus, choices and anything else that acts on a click, on
  // every kind of page: Tailwind's reset gives them the arrow.
  const controls =
    'button:not(:disabled), select:not(:disabled), summary, [role="button"], input[type="radio"]:not(:disabled), input[type="checkbox"]:not(:disabled), label:has(input[type="radio"], input[type="checkbox"]), a[href]';
  const wrong: string[] = [];
  for (const path of ["/", "/projects", "/pipelines", "/pipelines/fanout/1.0", "/pipelines/fanout/1.0/start", "/runs/fanout-draft-1", "/style"]) {
    await page.goto(path);
    await expect(page.getByRole("heading", { level: 1 })).toBeVisible();
    const found = await page.locator(controls).evaluateAll((els) =>
      els
        .filter((e) => (e as HTMLElement).offsetParent !== null && getComputedStyle(e).cursor !== "pointer")
        .map((e) => `${e.tagName.toLowerCase()} "${(e.textContent ?? "").trim().slice(0, 30)}": ${getComputedStyle(e).cursor}`),
    );
    wrong.push(...found.map((f) => `${path}: ${f}`));
  }
  expect(wrong).toEqual([]);
});
