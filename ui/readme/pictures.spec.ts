// Starts the sample runs, and takes the README's pictures of them, in light
// and dark. Each picture first checks that its page shows what the picture is
// for, so that a half-loaded or changed page is never saved.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { type Browser, expect, type Page, test } from "@playwright/test";

const IMAGES = join(import.meta.dirname, "../../docs/images");
const { gate } = JSON.parse(readFileSync(join(import.meta.dirname, "../test-results/readme.json"), "utf8")) as { gate: string };

/** Gray enough to show on GitHub's white, and on its near-black. */
const OUTLINE = { light: "#afb8c1", dark: "#656c76" };

async function logIn(browser: Browser, email: string): Promise<Page> {
  const page = await browser.newPage();
  await page.goto("/");
  await page.getByLabel("Email", { exact: true }).fill(email);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("navigation", { name: "Main" })).toBeVisible();
  return page;
}

/** Asks elrio as the person logged in on `page`, as its own pages do. */
async function ask<T>(page: Page, path: string, body?: unknown): Promise<T> {
  return (await page.evaluate(
    async ([path, body]) => {
      const res = await fetch(`/api/v1${path}`, body ? { method: "POST", headers: { "Content-Type": "application/json" }, body } : {});
      if (!res.ok) throw new Error(`${path}: ${res.status} ${await res.text()}`);
      return res.json();
    },
    [path, body ? JSON.stringify(body) : ""] as const,
  )) as T;
}

interface Run {
  number: string;
  state: string;
}

/** Starts a run, and waits for it to be over unless told not to. */
async function run(page: Page, pipeline: string, filed: { project: string } | { analysis: number }, title: string, state: string): Promise<string> {
  const { preview } = await ask<{ preview: string }>(page, "/launches/preview", { pipeline });
  const { run_id } = await ask<{ run_id: string }>(page, "/runs", { preview, ...filed, title, started_by: { type: "web_page" } });
  let seen: Run | undefined;
  await expect
    .poll(async () => (seen = await ask<Run>(page, `/runs/${run_id}`)).state, { message: `${pipeline}, ${title}`, timeout: 120_000 })
    .toBe(state);
  return seen?.number ?? run_id;
}

/** Saves the page as it is, in light and dark, in a window of this size:
 * tall enough for what the picture is for, and no taller. */
async function picture(page: Page, name: string, [width, height]: [number, number], shows: () => Promise<void>) {
  await page.setViewportSize({ width, height });
  for (const scheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme: scheme, reducedMotion: "reduce" });
    await page.evaluate(() => document.fonts.ready);
    await expect(page.getByText("Loading…")).toHaveCount(0);
    await shows();
    // Part of the picture, because GitHub takes styles out of a README.
    const style = await page.addStyleTag({
      content: `body::after { content: ""; position: fixed; inset: 0; z-index: 9999; border: 2px solid ${OUTLINE[scheme]}; pointer-events: none; }`,
    });
    await page.screenshot({ path: join(IMAGES, `${name}-${scheme}.png`) });
    await style.evaluate((e) => (e as Element).remove());
  }
}

test("the_pictures_in_the_readme", async ({ browser }) => {
  const jordan = await logIn(browser, "jordan@example.com");
  const sam = await logIn(browser, "sam@example.com");

  await run(sam, "atacseq@1.0", { project: "LIVER" }, "Day 3 after surgery", "succeeded");
  await run(jordan, "variants@2.0", { project: "ATLAS" }, "First four tissues", "succeeded");
  const failed = await run(sam, "rnaseq@1.0", { analysis: 1 }, "Batch 1", "failed");
  const good = await run(jordan, "rnaseq@1.1", { analysis: 1 }, "Batch 2", "succeeded");
  await ask(jordan, `/runs/${good}/sign-off`, { verdict: { type: "accepted" }, by: { type: "web_page" } });

  await jordan.goto(`/runs/${good.toLowerCase()}?tab=steps&step=salmon`);
  await picture(jordan, "run", [1120, 760], async () => {
    await expect(jordan.locator('[data-field="run-state"]')).toHaveText("Succeeded");
    await expect(jordan.locator('[data-node="steps.multiqc"]')).toBeInViewport();
    await expect(jordan.locator('[data-field="step-details"]')).toContainText("kidney_2");
  });

  await jordan.goto(`/runs/${failed.toLowerCase()}/steps/trim/kidney_2`);
  await picture(jordan, "failed-step", [1120, 545], async () => {
    await expect(jordan.locator('[data-field="stderr"]')).toContainText("kidney_2_R2.fastq has 3");
    await expect(jordan.locator('[data-field="peak-memory"]')).toBeInViewport();
    await expect(jordan.getByText("Trimming kidney_2")).toBeInViewport();
  });

  // One that is still running, with its first step done.
  await run(sam, "variants@2.1", { project: "LIVER" }, "Day 7 after surgery", "running");
  await jordan.goto("/");
  await picture(jordan, "runs", [1280, 520], async () => {
    await expect(jordan.getByRole("search", { name: "Filter the runs" })).toBeInViewport();
    await expect(jordan.locator("[data-run]")).toHaveCount(5);
    // Its filters are as wide as their longest choice, which the counts change.
    await expect(jordan.getByRole("combobox", { name: "Status" })).toContainText("Failed (1)");
    await expect(jordan.locator("[data-run]").first()).toContainText("8 of 17");
    await expect(jordan.locator("[data-run]").last()).toBeInViewport();
  });
  // Let it finish, so that no step is left behind.
  writeFileSync(gate, "");
  await expect.poll(async () => (await ask<Run[]>(jordan, "/runs"))[0]?.state, { timeout: 60_000 }).toBe("succeeded");
});
