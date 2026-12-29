// A task's page: what happened when one step ran, for one sample or once,
// then its log and its memory and CPU over time.
import { readFileSync } from "node:fs";
import AxeBuilder from "@axe-core/playwright";
import { expect, type Page, test } from "@playwright/test";
import { fixture, noBrowserErrors, runAt, startRun } from "./fixture";

test("a_tasks_page_shows_what_happened_in_that_task", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const run = fixture().runs.wide_failed;
  await page.goto(`/runs/${run}`);
  // From the run's failure banner.
  await page.locator('[data-field="failures"]').getByRole("link", { name: "SRX1603441_heart_rep2" }).click();
  await expect(page).toHaveURL(new RegExp(`/runs/${runAt("wide_failed")}/steps/quant/SRX1603441_heart_rep2$`));
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("quant[SRX1603441_heart_rep2]");
  const task = page.locator('[data-field="task"]');
  await expect(page.locator('[data-field="step-state"]')).toHaveText("failed");
  await expect(task).not.toContainText("failed");
  // The tool's own last error line, without opening the log.
  await expect(task.locator('[data-field="reason"]')).toHaveText(
    "exited with code 3: ERROR: library type IU is not supported",
  );
  await expect(task.locator('[data-field="stderr"]')).toContainText("library type IU is not supported");
  await expect(task).toContainText("Peak memory");
  // Its own log and chart, and nothing about the sample's other steps.
  await expect(page.locator('[data-field="log"]')).toContainText("library type IU is not supported");
  await expect(page.locator("[data-step]")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("a_tasks_results_are_listed", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.wide_ok}/steps/trim/SRX1603400_liver_rep1`);
  const task = page.locator('[data-field="task"]');
  await expect(page.locator('[data-field="step-state"]')).toHaveText("succeeded");
  await expect(task.getByRole("link", { name: "r1" })).toBeVisible();
  await expect(task.getByRole("link", { name: "r2" })).toBeVisible();
});

test("a_step_that_printed_nothing_says_so", async ({ page }) => {
  const errors = noBrowserErrors(page);
  // trim only joins files, and prints nothing.
  await page.goto(`/runs/${fixture().runs.wide_ok}/steps/trim/SRX1603400_liver_rep1`);
  // One line says so, with no empty box and nothing to search.
  await expect(page.locator('[data-field="log-empty"]')).toHaveText("This step printed nothing.");
  await expect(page.locator('[data-field="log"]')).toBeHidden();
  await expect(page.getByLabel("Search the log")).toHaveCount(0);
  await expect(page.getByText("It ran too briefly to draw.")).toBeVisible();
  expect(errors).toEqual([]);
});

test("a_readable_address_for_a_samples_step", async ({ page }) => {
  // From the run, through the step's list of samples.
  await page.goto(`/runs/${fixture().runs.fanout}`);
  await page.locator('[data-step="count"] > button[aria-expanded]').click();
  await page.locator('[data-step="count"]').getByRole("link", { name: "alpha" }).click();
  await expect(page).toHaveURL(new RegExp(`/runs/${runAt("fanout")}/steps/count/alpha$`));
  await expect(page.getByRole("heading", { name: "count[alpha]" })).toBeVisible();
});

test("a_running_step_is_followed", async ({ page }) => {
  test.setTimeout(90_000);
  const { run, done } = await startRun("slow");
  await page.goto(`/runs/${run}/steps/repeat`);
  const log = page.locator('[data-field="log"]');
  // toytool prints line1 to line20, one a second.
  await expect(log).toContainText("line3", { timeout: 15_000 });
  const firstSeen = await log.innerText();
  expect(firstSeen).not.toContain("line20");
  await expect(log).toContainText("line12", { timeout: 15_000 });
  // The view stays at the newest line.
  const box = await log.evaluate((el) => ({ top: el.scrollTop, height: el.clientHeight, total: el.scrollHeight }));
  expect(box.top + box.height).toBeGreaterThanOrEqual(box.total - 40);
  await done;
  await expect(log).toContainText("line20", { timeout: 10_000 });
});

test("a_steps_memory_and_cpu_are_charted", async ({ page }) => {
  test.setTimeout(90_000);
  const { run, done } = await startRun("slow");
  await done;
  await page.goto(`/runs/${run}/steps/repeat`);
  const chart = page.locator('[data-field="memory-chart"]');
  await expect(chart).toBeVisible();
  // A reading about every 5 seconds over 20 seconds.
  const points = Number(await chart.getAttribute("data-points"));
  expect(points).toBeGreaterThanOrEqual(1);
  await expect(chart.locator('[data-field="requested"]')).toHaveCount(1);
  await expect(page.locator("figcaption").getByText(/of 100 MB asked for|was not measured/)).toBeVisible();
  const cpu = Number(await page.locator('[data-field="cpu-chart"]').getAttribute("data-points"));
  expect(cpu).toBeGreaterThanOrEqual(3);
});

test("a_steps_chart_shows_file_cache_apart_from_memory_in_use", async ({ page }) => {
  const { ok } = fixture().runs;
  // The readings of a step that reads a big reference on a Linux worker:
  // memory in use stays near 200 MB while file cache fills the 2,000 MB.
  await page.route(`**/api/v1/runs/${ok}/steps/repeat/readings*`, (route) => {
    const MB = 2 ** 20;
    const readings = [5, 10, 15, 20].map((s, i) => ({
      ts_ms: Date.now(),
      reading: {
        elapsed_ms: s * 1000,
        memory_bytes: { accuracy: "exact", value: (500 + 500 * i) * MB },
        memory_peak_bytes: { accuracy: "exact", value: (500 + 500 * i) * MB },
        memory_in_use_bytes: { accuracy: "sampled", value: (180 + 10 * i) * MB },
        memory_in_use_peak_bytes: { accuracy: "sampled", value: (180 + 10 * i) * MB },
      },
    }));
    return route.fulfill({ json: { step: "repeat", attempt: "a", requested: { cpus: 1, memory_mb: 2000 }, readings } });
  });
  await page.goto(`/runs/${ok}/steps/repeat`);
  const chart = page.locator('[data-field="memory-chart"]');
  await expect(chart).toBeVisible();
  await expect(chart.locator('[data-field="with-cache"]')).toHaveCount(1);
  // Values to read off: the axes, and a reading where the pointer is.
  await expect(page.locator('[data-field="memory-chart-values"] > span')).toHaveText(["2,400 MB", "1,200 MB", "0 MB"]);
  await expect(page.locator('[data-field="memory-chart-times"]')).toHaveText("0s20s");
  const size = (await chart.boundingBox())!;
  await chart.hover({ position: { x: size.width * 0.52, y: 20 } });
  await expect(page.locator('[data-field="memory-chart-reading"]')).toHaveText("10s: 190 MB");
  await expect(page.locator("figcaption").first()).toHaveText(
    "Memory in use over 20 s: peak 210 MB of 2,000 MB asked for; up to 2,000 MB with file cache, which is freed when the step needs it",
  );
});

test("a_steps_chart_shows_only_its_last_machine", async ({ page }) => {
  const { ok } = fixture().runs;
  const MB = 2 ** 20;
  // 20 minutes on a machine that was reclaimed, then 20 s on the next.
  await page.route(`**/api/v1/runs/${ok}/steps/repeat/readings*`, (route) => {
    const readings = [600, 1200, 0, 10, 20].map((s) => ({
      ts_ms: Date.now(),
      reading: { elapsed_ms: s * 1000, ...(s ? { memory_in_use_bytes: { accuracy: "sampled", value: (s > 100 ? 1900 : 200) * MB } } : {}) },
    }));
    return route.fulfill({ json: { step: "repeat", attempt: "a", requested: { cpus: 1, memory_mb: 2000 }, readings } });
  });
  await page.goto(`/runs/${ok}/steps/repeat`);
  await expect(page.locator("figcaption").first()).toContainText("Memory in use over 20 s: peak 200 MB of 2,000 MB asked for");
});

test("a_64_mib_log_scrolls", async ({ page }) => {
  test.setTimeout(120_000);
  await page.goto(`/runs/${fixture().runs.big}/steps/repeat`);
  const log = page.locator('[data-field="log"]');
  const lineCount = page.locator('[data-field="line-count"]');
  // About a million lines of 64 bytes, from "first" to "last".
  await expect
    .poll(async () => Number((await lineCount.innerText()).replace(/\D/g, "")), { timeout: 60_000 })
    .toBeGreaterThan(1_000_000);
  // A finished log opens at its end, where errors usually are.
  await expect(log).toContainText("last", { timeout: 10_000 });
  // Only the visible lines are drawn, however long the log.
  expect(await log.locator("[data-line]").count()).toBeLessThan(200);
  // Jumping to the top is quick.
  const started = Date.now();
  await log.evaluate((el) => (el.scrollTop = 0));
  await expect(log).toContainText("first", { timeout: 5_000 });
  expect(Date.now() - started).toBeLessThan(5_000);
  // So is finding something near its end, and wrapping what is on screen.
  await page.getByLabel("Search the log").fill("last");
  await expect(page.locator('[data-field="found"]')).toHaveText("1 of 1", { timeout: 5_000 });
  await expect(log.locator("mark")).toHaveText("last");
  await page.getByLabel("Wrap long lines").check();
  await expect(log.locator("mark")).toBeVisible();
});

/** Stands in for the log of `ok`'s first step. */
async function fakeLog(page: Page, text: string) {
  await page.route(/\/steps\/repeat\/log/, async (route) => {
    const response = await route.fetch();
    const [first, ...rest] = (await response.text()).trimEnd().split("\n").map((l) => JSON.parse(l) as Record<string, unknown>);
    const end = rest.pop();
    await route.fulfill({ response, body: [{ ...first, text }, end].map((l) => JSON.stringify(l)).join("\n") + "\n" });
  });
  await page.goto(`/runs/${fixture().runs.ok}/steps/repeat`);
}

test("a_log_can_be_searched_wrapped_and_saved", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const lines = Array.from({ length: 500 }, (_, i) => `read ${i}`);
  lines[20] = "finished with 0 errors";
  lines[21] = "No. of allowed errors: 1";
  lines[22] = "Maximum error rate: 10%";
  lines[100] = "ERROR: library (type IU) is not supported";
  lines[300] = `Library ${"x".repeat(2000)}`;
  await fakeLog(page, `${lines.join("\n")}\n`);
  const log = page.locator('[data-field="log"]');
  const found = page.locator('[data-field="found"]');
  const here = log.locator("[aria-current]");
  await expect(log).toContainText("read 499");
  // The first line that reports an error, and not the one that counts none.
  await page.getByRole("button", { name: "First error" }).click();
  await expect(here).toHaveText("ERROR: library (type IU) is not supported");
  await expect(here).toBeInViewport();
  // Any case, one line after another, and round to the first again.
  await page.getByLabel("Search the log").fill("LIBRARY");
  await expect(found).toHaveText("1 of 2");
  await expect(here).toContainText("ERROR: library");
  await page.getByRole("button", { name: "Next match" }).click();
  await expect(found).toHaveText("2 of 2");
  await expect(here).toBeInViewport();
  await expect(here.locator("mark")).toHaveText("Library");
  await page.getByLabel("Search the log").press("Enter");
  await expect(found).toHaveText("1 of 2");
  await page.getByLabel("Search the log").press("Shift+Enter");
  await expect(found).toHaveText("2 of 2");
  // A long line needs scrolling sideways until it is wrapped.
  const wide = () => log.evaluate((el) => el.scrollWidth > el.clientWidth);
  expect(await wide()).toBe(true);
  await page.getByLabel("Wrap long lines").check();
  await expect.poll(wide).toBe(false);
  await expect.poll(async () => (await here.boundingBox())?.height ?? 0).toBeGreaterThan(60);
  // Its brackets are only brackets.
  await page.getByLabel("Search the log").fill("(type");
  await expect(found).toHaveText("1 of 1");
  await page.getByLabel("Search the log").fill("nowhere");
  await expect(found).toHaveText("Not found");
  await expect(page.getByRole("button", { name: "Next match" })).toBeDisabled();
  // Everything is saved, however little is on screen.
  const saving = page.waitForEvent("download");
  await page.getByRole("button", { name: "Download" }).click();
  const file = await saving;
  expect(file.suggestedFilename()).toMatch(/^[\w.-]+-repeat\.log$/);
  expect(readFileSync(await file.path(), "utf8")).toBe(`${lines.join("\n")}\n`);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.getByRole("button", { name: "Copy" }).click();
  await expect(page.getByText("Copied")).toBeVisible();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(`${lines.join("\n")}\n`);
  const a11y = await new AxeBuilder({ page }).withTags(["wcag2a", "wcag2aa", "wcag21aa"]).analyze();
  expect(a11y.violations.map((v) => v.id)).toEqual([]);
  expect(errors).toEqual([]);
});

test("a_reused_step_links_to_its_source_runs_log", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.reused}/steps/repeat`);
  const words = page.getByText(/^This step was reused from/);
  await expect(words).toBeVisible();
  await words.getByRole("link", { name: fixture().numbers.ok ?? "" }).click();
  await expect(page).toHaveURL(new RegExp(`/runs/${runAt("ok")}/steps/repeat$`));
  await expect(page.locator('[data-field="log"]')).toContainText("hello");
});

test("a_reclaimed_tasks_page_lists_each_machine_it_lost", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const run = fixture().runs.reclaimed;
  await page.goto(`/runs/${run}`);
  const banner = page.locator('[data-field="failures"]');
  await expect(banner).toContainText("its machine was reclaimed 3 times");
  await banner.getByRole("link", { name: "SRX1603400_liver_rep1" }).click();
  await expect(page).toHaveURL(new RegExp(`/runs/${runAt("reclaimed")}/steps/star/SRX1603400_liver_rep1$`));
  const task = page.locator('[data-field="task"]');
  await expect(task.locator('[data-field="reason"]')).toHaveText("its machine was reclaimed 3 times");
  const handbacks = task.locator('[data-field="handbacks"] li');
  await expect(handbacks).toHaveCount(3);
  await expect(handbacks.first()).toHaveText(
    "Its machine was reclaimed after 52m 00s (notice from AWS for 2026-11-12T10:02:00Z), so the task went back on the queue.",
  );
  expect(errors).toEqual([]);
});

test("a_task_page_says_what_its_machine_could_not_do", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const run = fixture().runs.reclaimed;
  const fault = { doing: "saving_results", message: "S3 refused the request" };
  await page.route(`**/api/v1/runs/${run}`, async (route) => {
    const res = await route.fetch();
    const view = await res.json();
    const step = view.steps["star[SRX1603400_liver_rep1]"];
    step.failure = { type: "machine_fault", times: 3, fault };
    for (const h of step.attempts[0].handed_back) Object.assign(h, { notice: null, fault });
    await route.fulfill({ response: res, json: view });
  });
  await page.goto(`/runs/${run}/steps/star/SRX1603400_liver_rep1`);
  const task = page.locator('[data-field="task"]');
  await expect(task.locator('[data-field="reason"]')).toHaveText(
    "its machine failed 3 times, the last while saving its results: S3 refused the request",
  );
  await expect(task.locator('[data-field="handbacks"] li').first()).toHaveText(
    "Its machine failed while saving its results: S3 refused the request. The task went back on the queue, for another machine.",
  );
  expect(errors).toEqual([]);
});

test("a_task_that_ran_under_emulation_says_so", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const run = fixture().runs.wide_ok;
  // As an Apple Silicon Mac records an Intel image's attempt.
  await page.route(`**/api/v1/runs/${run}`, async (route) => {
    const res = await route.fetch();
    const view = await res.json();
    const step = view.steps["trim[SRX1603400_liver_rep1]"];
    step.attempts[step.attempts.length - 1].usage.machine = {
      os: "macos",
      platform: "linux/arm64",
      image_platform: "linux/amd64",
      emulated: true,
    };
    await route.fulfill({ response: res, json: view });
  });
  await page.goto(`/runs/${run}/steps/trim/SRX1603400_liver_rep1`);
  const task = page.locator('[data-field="task"]');
  await expect(task.locator('[data-field="emulated"]')).toHaveText(
    "Ran under emulation on an Apple Silicon Mac: its image is built for linux/amd64. Emulation is often 2 to 5 times slower, and now and then a tool fails.",
  );
  // A task that ran natively says nothing about it.
  await page.goto(`/runs/${fixture().runs.wide_failed}/steps/quant/SRX1603441_heart_rep2`);
  await expect(page.locator('[data-field="task"]')).toContainText("Peak memory");
  await expect(page.locator('[data-field="emulated"]')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("a_search_finds_a_line_that_was_still_being_written", async ({ page }) => {
  await page.addInitScript(() => {
    const real = window.fetch;
    window.fetch = (input, init) => {
      if (!String(input).includes("/steps/repeat/log")) return real(input, init);
      const body = new ReadableStream<Uint8Array>({
        start(c) {
          const say = (l: object) => c.enqueue(new TextEncoder().encode(`${JSON.stringify(l)}\n`));
          Object.assign(window, { say: (text: string) => say({ type: "output", stream: "stdout", text }) });
        },
      });
      return Promise.resolve(new Response(body));
    };
  });
  await page.goto(`/runs/${fixture().runs.ok}/steps/repeat`);
  const say = (text: string) => page.evaluate((t) => (window as unknown as { say: (t: string) => void }).say(t), text);
  await page.waitForFunction(() => "say" in window);
  await say("one line\nreads fou");
  await expect(page.locator('[data-field="line-count"]')).toHaveText("2 lines");
  await page.getByLabel("Search the log").fill("found");
  await expect(page.locator('[data-field="found"]')).toHaveText("Not found");
  await say("nd: 12");
  await expect(page.locator('[data-field="found"]')).toHaveText("1 line");
  await say("\nfound again\n");
  await expect(page.locator('[data-field="found"]')).toHaveText("2 lines");
});
