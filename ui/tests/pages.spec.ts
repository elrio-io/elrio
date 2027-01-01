// Every page, opened from its own address: no browser errors, the
// accessibility checks, light and dark, and no sideways scrolling on a phone.
import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import { fixture, noBrowserErrors, runAt, signIn } from "./fixture";

async function pages(): Promise<[string, string][]> {
  const f = fixture();
  const view = (await (await fetch(`${f.url}/api/v1/runs/${f.runs.ok}`)).json()) as {
    steps: Record<string, { outputs: { digest: string }[] }>;
  };
  const file = view.steps["count"]?.outputs[0]?.digest ?? "";
  const plots = (await (await fetch(`${f.url}/api/v1/runs/plots-1`)).json()) as {
    steps: Record<string, { name: string; outputs: { file_name: string; digest: string }[] }>;
  };
  const kinds = Object.values(plots.steps).flatMap((s) =>
    s.outputs.map((o): [string, string] => [`the file ${o.file_name}`, `/files/${o.digest}?run=plots-1&step=${s.name}`]),
  );
  return [
    ["runs", "/"],
    ["a run", `/runs/${f.runs.ok}`],
    ["a run with every kind of result", "/runs/plots-1"],
    ["a failed run", `/runs/${f.runs.failed}`],
    ["a lost run", `/runs/${f.runs.lost}`],
    ["an interrupted run", `/runs/${f.runs.interrupted}`],
    ["a fanned-out run", `/runs/${f.runs.fanout}`],
    ...["steps", "results", "inputs", "history"].map((tab) => [`a run's ${tab}`, `/runs/${f.runs.fanout}?tab=${tab}`] as [string, string]),
    ["a failed run's graph", `/runs/${f.runs.wide_failed}?tab=steps`],
    ["a step", `/runs/${f.runs.ok}/steps/repeat`],
    ["a sample's step", `/runs/${f.runs.fanout}/steps/count/alpha`],
    ["a file", `/files/${file}`],
    ...kinds,
    ["pipelines", "/pipelines"],
    ["a pipeline", "/pipelines/fanout/1.0"],
    ["a pipeline's runs", "/pipelines/fanout/1.0?tab=runs"],
    ["a pipeline's versions", "/pipelines/fanout/1.0?tab=versions"],
    ["a pipeline's images", "/pipelines/fanout/1.0?tab=images"],
    ["a pipeline with a decision", "/pipelines/gated/1.0"],
    ["a launch form", "/pipelines/fanout/1.0/start"],
    ["the style guide", "/style"],
    ["a run of 96 samples", `/runs/${f.runs.wide_ok}`],
    ["a run of 96 samples with 3 failed", `/runs/${f.runs.wide_failed}`],
    ["a failed task", `/runs/${f.runs.wide_failed}/steps/quant/SRX1603405_heart_rep2`],
    ["a pipeline of 96 samples", "/pipelines/wide/1.0"],
    ["analyses", "/analyses"],
    ["an analysis", "/analyses/1"],
    ["a project's analyses", "/projects/atlas?tab=analyses"],
    ["what is in no project", "/projects/-"],
    ["a comparison", `/runs/${runAt("ok")}/compare/${runAt("failed")}`],
    ["what to compare a run with", `/runs/${runAt("ok")}/compare`],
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
    // The report tries what it may not do, and the browser says so
    // (results.spec.ts).
    if (name === "the file report.html") errors.length = 0;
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

test("on_a_phone_every_cell_of_a_table_is_in_sight_under_its_label", async ({ page }) => {
  test.setTimeout(120_000);
  // The others are small windows: the sidebar leaves a table little room there too.
  for (const width of [390, 800, 1000]) {
    await page.setViewportSize({ width, height: 844 });
    let tables = 0;
    for (const [name, path] of await pages()) {
      await page.goto(path);
      await settle(page);
      const seen = await page.evaluate(() => {
        const bad: string[] = [];
        const all = document.querySelectorAll('[data-component="ScrollTable"]');
        for (const table of all) {
          const box = table.getBoundingClientRect();
          for (const row of table.querySelectorAll('[role="row"]')) {
            const cells = [...row.querySelectorAll('[role="cell"]')].map((c) => ({ c, r: c.getBoundingClientRect() }));
            for (const { c, r } of cells) {
              const what = c.textContent ?? "";
              if (r.right > box.right + 1) bad.push(`cut off: ${what}`);
              if (c.scrollWidth > c.clientWidth + 1) bad.push(`too wide for its place: ${what}`);
              if (cells.some((o) => o.c !== c && o.r.left < r.right - 1 && r.left < o.r.right - 1 && o.r.top < r.bottom - 1 && r.top < o.r.bottom - 1))
                bad.push(`overlaps another: ${what}`);
            }
          }
        }
        return { bad, tables: all.length };
      });
      expect(seen.bad, `${name} at ${width}`).toEqual([]);
      tables += seen.tables;
    }
    expect(tables).toBeGreaterThan(4);
  }
  // A run's status, and how far it got, are read without scrolling sideways.
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/?status=failed");
  const run = page.locator("[data-run]").first();
  await expect(run.getByText("Status", { exact: true })).toBeVisible();
  await expect(run.locator('[data-field="state"]')).toBeInViewport({ ratio: 1 });
  await expect(run.locator('[data-field="progress"]')).toBeInViewport({ ratio: 1 });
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

test("each_pages_tab_says_what_it_shows", async ({ page }) => {
  const f = fixture();
  for (const [path, title] of [
    ["/", "Runs · elrio"],
    [`/runs/${f.runs.fanout}`, "FANOUT-DRAFT-1 · Batch 3 · elrio"],
    [`/runs/${f.runs.fanout}/steps/count/alpha`, "count[alpha] · FANOUT-DRAFT-1 · elrio"],
    ["/projects/atlas", "Tumour atlas · elrio"],
    ["/analyses/1", "Batch 3 quantification · elrio"],
    ["/pipelines/fanout/1.0", "fanout 1.0 · elrio"],
    ["/pipelines/fanout/1.0/start", "Start fanout 1.0 · elrio"],
    ["/nowhere", "Page not found · elrio"],
  ] as const) {
    await page.goto(path);
    await expect(page, path).toHaveTitle(title);
  }
  // Moving on inside the pages changes it too.
  await page.locator("nav:visible").getByRole("link", { name: "Pipelines" }).click();
  await expect(page).toHaveTitle("Pipelines · elrio");
});

test("the_menu_shows_which_part_a_page_belongs_to", async ({ page }) => {
  const f = fixture();
  const file = (await pages()).find(([name]) => name === "a file")?.[1] ?? "";
  for (const [path, part] of [
    ["/", "Runs"],
    [`/runs/${f.runs.ok}`, "Runs"],
    [`/runs/${f.runs.ok}/steps/repeat`, "Runs"],
    [file, "Runs"],
    ["/projects/atlas", "Projects"],
    ["/analyses", "Projects"],
    ["/analyses/1", "Projects"],
    ["/builds", "Pipelines"],
    ["/pipelines/fanout/1.0/start", "Pipelines"],
  ] as const) {
    await page.goto(path);
    const here = page.locator("nav:visible li a[aria-current]");
    await expect(here, path).toHaveText([part]);
  }
});

test("the_menu_is_short_and_shows_settings_to_those_who_may_change_them", async ({ page }) => {
  const menu = page.locator("nav:visible").getByRole("link");
  await page.goto("/");
  await expect(menu).toHaveText(["elrio", "Runs", "Pipelines", "Projects"].map((l) => new RegExp(`${l}$`)));
  // A member has agents of their own, and changes no accounts.
  await signIn(page, "/", "lee@example.com");
  await expect(page.locator("nav:visible li")).toHaveText([/^Runs$/, /^Pipelines$/, /^Projects$/, /^Requests/, /^Agents$/]);
  // Left first: a page that is logged out goes to the login by itself.
  await page.goto("about:blank");
  await page.context().clearCookies();
  await signIn(page, "/", "priya@example.com");
  await expect(page.locator("nav:visible li")).toHaveText([/^Runs$/, /^Pipelines$/, /^Projects$/, /^Requests/, /^Accounts$/, /^Agents$/]);
  await expect(page.locator("nav:visible").getByRole("list", { name: "Settings" }).getByRole("listitem")).toHaveCount(2);
});

test("an_address_with_nothing_behind_it_says_so_and_leads_on", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  for (const [path, title, way] of [
    ["/nowhere", "Page not found", "See all runs"],
    ["/runs/rnaseq-99", "Run not found", "See all runs"],
    [`/runs/${fixture().runs.ok}/steps/nothing`, "Step not found", "See the run"],
    [`/files/${"0".repeat(64)}`, "File not found", "See all runs"],
    ["/analyses/999", "Analysis not found", "See all analyses"],
    ["/projects/nope", "Project not found", "See all projects"],
    ["/pipelines/nope/1.0", "Pipeline not found", "See all pipelines"],
    ["/pipelines/nope/1.0/start", "Pipeline not found", "See all pipelines"],
    ["/builds/01K00000000000000000000000", "Build not found", "See all builds"],
  ] as const) {
    await page.goto(path);
    const heading = page.getByRole("heading", { level: 1 });
    await expect(heading, path).toHaveText(title);
    // Clear of the window's edge.
    expect((await heading.boundingBox())?.y ?? 0, path).toBeGreaterThan(10);
    await expect(page.getByRole("link", { name: way }), path).toBeVisible();
  }
  await page.goto("/runs/rnaseq-99");
  await page.getByRole("link", { name: "See all runs" }).click();
  await expect(page).toHaveURL(/\/$/);
});
