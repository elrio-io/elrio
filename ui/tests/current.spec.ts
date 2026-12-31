// Pages that say what is happening now: when they stop being up to date,
// which steps wait for a machine, and how long a step has really run.
import { expect, test, type Page } from "@playwright/test";
import { fixture, openStep, startRun } from "./fixture";

type Json = Record<string, any>; // eslint-disable-line @typescript-eslint/no-explicit-any

const notice = (page: Page) => page.locator('[data-field="not-updating"]');

/** Answers the list of runs, or a run, with what `change` makes of it. */
async function changed<T>(page: Page, path: string | RegExp, change: (body: T) => T) {
  await page.route(path, async (route) => {
    const res = await route.fetch();
    await route.fulfill({ response: res, json: change((await res.json()) as T) });
  });
}

test("a_list_that_answers_slowly_still_updates", async ({ page }) => {
  // Every answer takes longer than the time between two of them.
  let n = 0;
  await page.route("**/api/v1/runs?*", async (route) => {
    const res = await route.fetch();
    const list = (await res.json()) as Json[];
    n += 1;
    const title = `answer ${n}`;
    await new Promise((r) => setTimeout(r, 3_000));
    await route
      .fulfill({ response: res, json: list.map((r, i) => (i === 0 ? { ...r, state: "running", ended_ms: null, title } : r)) })
      .catch(() => {});
  });
  await page.goto("/");
  await expect(page.getByText("answer 1", { exact: true })).toBeVisible();
  await expect(page.getByText("answer 2", { exact: true })).toBeVisible({ timeout: 15_000 });
});

test("a_list_that_stops_updating_says_so_and_recovers", async ({ page }) => {
  let away = false;
  await page.route("**/api/v1/runs?*", async (route) => {
    if (away) return route.fulfill({ status: 503, json: { error: "the database is away" } });
    const res = await route.fetch();
    const list = (await res.json()) as Json[];
    await route.fulfill({ response: res, json: list.map((r, i) => (i === 0 ? { ...r, state: "running", ended_ms: null } : r)) });
  });
  await page.goto("/");
  const rows = page.locator("[data-run]");
  await expect(rows.first()).toBeVisible();
  await expect(notice(page)).toHaveCount(0);
  away = true;
  await expect(notice(page)).toContainText("This page is not updating", { timeout: 10_000 });
  await expect(notice(page)).toContainText("the database is away");
  // What it last heard stays.
  await expect(rows.first()).toBeVisible();
  away = false;
  await expect(notice(page)).toHaveCount(0, { timeout: 10_000 });
});

test("a_list_that_hears_nothing_says_so", async ({ page }) => {
  let silent = false;
  await page.route("**/api/v1/runs?*", async (route) => {
    if (silent) return; // Never answered.
    const res = await route.fetch();
    const list = (await res.json()) as Json[];
    await route.fulfill({ response: res, json: list.map((r, i) => (i === 0 ? { ...r, state: "running", ended_ms: null } : r)) });
  });
  await page.goto("/");
  await expect(page.locator("[data-run]").first()).toBeVisible();
  silent = true;
  await expect(notice(page)).toContainText("This page is not updating", { timeout: 20_000 });
});

test("a_page_that_could_not_load_loads_once_the_server_is_back", async ({ page }) => {
  let away = true;
  await page.route("**/api/v1/runs?*", (route) =>
    away ? route.fulfill({ status: 503, json: { error: "the database is away" } }) : route.continue(),
  );
  await page.goto("/");
  await expect(page.getByRole("alert")).toContainText("the database is away");
  away = false;
  await expect(page.locator("[data-run]").first()).toBeVisible({ timeout: 10_000 });
});

test("a_run_started_elsewhere_appears_on_an_open_list", async ({ page }) => {
  await page.goto("/");
  await expect(page.locator("[data-run]").first()).toBeVisible();
  const { run, done, release } = await startRun("held");
  await expect(page.locator(`[data-run="${run}"]`)).toBeVisible({ timeout: 15_000 });
  release();
  await done;
});

/** A run of `wide` with its steps as `change` leaves them. */
const quantOf = (v: Json) => Object.values(v.steps as Record<string, Json>).filter((s) => s.group === "quant");

test("a_step_waiting_for_a_machine_says_so", async ({ page }) => {
  const minute = 60_000;
  const now = Date.now();
  const asked = { started_ms: now - 5 * minute, ended_ms: null, outcome: null, usage: null, handed_back: [] };
  const change = (v: Json): Json => {
    v.state = "running";
    v.ended_ms = null;
    quantOf(v).forEach((s, i) => {
      s.state = i < 2 ? "running" : "queued";
      s.waiting_since_ms = i < 2 ? null : now - 5 * minute;
      s.ended_ms = null;
      s.outputs = [];
      s.attempts = [{ ...s.attempts[0], ...asked }];
      // Two minutes of waiting, then three of running.
      s.reading =
        i < 2
          ? { attempt: s.attempts[0].id, seq: 1, ts_ms: now, reading: { elapsed_ms: 3 * minute }, requested: { cpus: 1, memory_mb: 1000 } }
          : null;
    });
    return v;
  };
  const run = fixture().runs.wide_ok;
  await changed(page, /\/api\/v1\/runs\/[^/]+$/, change);
  await page.goto(`/runs/${run}`);
  const quant = page.locator('[data-step="quant"]');
  await expect(quant).toContainText("2 running · 94 waiting for a machine");
  // Its time is what the steps ran, not what they waited.
  await expect(quant).toContainText(/3m \d+s/);
  const waiting = (await openStep(page, "quant")).locator("[data-task]").filter({ hasText: "waiting for a machine" }).first();
  await expect(waiting).toBeVisible();
  const key = await waiting.getAttribute("data-task");
  await page.goto(`/runs/${run}/steps/quant/${key}`);
  await expect(page.locator('[data-field="step-state"]')).toHaveText("waiting for a machine");
  await expect(page.getByText(/^Waiting since /)).toBeVisible();
  await expect(page.getByText(/^Running for/)).toHaveCount(0);
  await expect(page.getByText("It is waiting for a machine to run on, so it has no log yet.")).toBeVisible();
});

test("a_steps_time_does_not_include_its_wait", async ({ page }) => {
  // It waited ten minutes, then ran for 200 seconds.
  await changed<Json>(page, /\/api\/v1\/runs\/[^/]+$/, (v) => {
    const s = v.steps["merge"] as Json;
    const a = s.attempts[0];
    a.started_ms = a.ended_ms - 800_000;
    a.usage.wall_ms = 200_000;
    return v;
  });
  await page.goto(`/runs/${fixture().runs.wide_ok}/steps/merge`);
  await expect(page.getByText("Ran for 3m 20s")).toBeVisible();
  await expect(page.getByText("Ran for 3m 20s", { exact: true })).toBeVisible();
});

test("the_list_counts_steps_waiting_for_a_machine", async ({ page }) => {
  await changed<Json[]>(page, "**/api/v1/runs?*", (list) =>
    list.map((r, i) =>
      i === 0 ? { ...r, state: "running", ended_ms: null, steps: { ...r.steps, total: 9, done: 1, reused: 0, failed: 0, running: 3, queued: 5 } } : r,
    ),
  );
  await page.goto("/");
  await expect(page.locator("[data-run]").first()).toContainText("1 of 9 tasks, 3 running, 5 waiting for a machine");
});

test("a_page_opened_while_the_server_is_silent_says_so", async ({ page }) => {
  test.setTimeout(60_000);
  // Connected, but never answered.
  let silent = true;
  await page.route(/\/api\/v1\/runs(\/[^/]+)?(\?.*)?$/, (route) => (silent ? undefined : route.continue()));
  await page.goto("/");
  await expect(notice(page)).toContainText("The server has not answered yet", { timeout: 20_000 });
  await page.goto(`/runs/${fixture().runs.ok}`);
  await expect(notice(page)).toContainText("The server has not answered yet", { timeout: 20_000 });
  silent = false;
});

test("a_page_asks_again_when_its_first_question_is_never_answered", async ({ page }) => {
  await page.clock.install();
  let asked = 0;
  await page.route("**/api/v1/runs?*", (route) => {
    asked += 1;
    return asked === 1 ? undefined : route.continue();
  });
  await page.goto("/");
  await expect.poll(() => asked).toBe(1);
  await page.clock.runFor(65_000);
  await expect(page.locator("[data-run]").first()).toBeVisible();
  await expect(notice(page)).toHaveCount(0);
});

test("a_step_on_another_machine_starts_its_time_again", async ({ page }) => {
  // 20 minutes on a machine that was reclaimed, and 30 seconds on the next.
  const minute = 60_000;
  let measured = false;
  await changed<Json>(page, /\/api\/v1\/runs\/[^/]+$/, (v) => {
    const s = v.steps["merge"] as Json;
    const now = Date.now();
    v.state = "running";
    v.ended_ms = s.ended_ms = null;
    s.state = "running";
    s.outputs = [];
    s.attempts = [{ ...s.attempts[0], started_ms: now - 40 * minute, ended_ms: null, outcome: null, usage: null }];
    const reading = { elapsed_ms: measured ? minute / 2 : 0 };
    s.reading = { attempt: s.attempts[0].id, seq: 241, ts_ms: measured ? now : now - minute, reading, requested: { cpus: 1, memory_mb: 1000 } };
    return v;
  });
  const address = `/runs/${fixture().runs.wide_ok}/steps/merge`;
  await page.goto(address);
  await expect(page.locator('[data-field="step-state"]')).toHaveText("running");
  await expect(page.getByText(/^Running for/)).toHaveCount(0);
  measured = true;
  await page.goto(address);
  await expect(page.getByText(/^Running for 3\d(\.\d)? ?s/)).toBeVisible();
});

test("a_run_page_shows_at_once_that_a_step_waits", async ({ page }) => {
  // Its stream stays open, so that the page does not ask by itself.
  await page.addInitScript(() => {
    class Stream extends EventTarget {
      static CLOSED = 2;
      readyState = 1;
      onopen?: () => void;
      constructor() {
        super();
        (window as unknown as { stream: Stream }).stream = this;
        setTimeout(() => {
          this.onopen?.();
          this.dispatchEvent(new Event("open"));
        });
      }
      close() {}
    }
    (window as unknown as { EventSource: unknown }).EventSource = Stream;
  });
  let queued = false;
  await changed<Json>(page, /\/api\/v1\/runs\/[^/]+$/, (v) => {
    v.state = "running";
    v.ended_ms = null;
    if (!queued) return v;
    const s = v.steps["merge"] as Json;
    s.state = "queued";
    s.ended_ms = null;
    s.waiting_since_ms = Date.now();
    return v;
  });
  await page.goto(`/runs/${fixture().runs.wide_ok}`);
  const merge = page.locator('[data-step="merge"]');
  await expect(merge).toBeVisible();
  await page.waitForTimeout(2_500);
  queued = true;
  await page.evaluate(() => {
    const { stream } = window as unknown as { stream: EventTarget };
    stream.dispatchEvent(new MessageEvent("waiting", { data: JSON.stringify({ steps: ["merge"] }) }));
  });
  await expect(merge).toContainText("waiting for a machine", { timeout: 5_000 });
});

test("a_run_page_keeps_up_without_its_stream", async ({ page }) => {
  test.setTimeout(90_000);
  const { run, done, release } = await startRun("held");
  // A gateway in front of a server that is restarting: the browser does not
  // try such an answer again by itself.
  let tries = 0;
  await page.route("**/api/v1/runs/*/events", (route) => {
    tries += 1;
    return route.fulfill({ status: 502 });
  });
  await page.goto(`/runs/${run}`);
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Running");
  release();
  await done;
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded", { timeout: 8_000 });
  // And it goes on trying to follow.
  await expect.poll(() => tries).toBeGreaterThan(1);
});

test("a_launch_that_is_starting_says_so_until_it_runs", async ({ page }) => {
  const run = fixture().runs.ok;
  let started = false;
  await page.route(`**/api/v1/runs/${run}`, (route) =>
    started ? route.continue() : route.fulfill({ status: 404, json: { error: `no run ${run}` } }),
  );
  await page.route(`**/api/v1/launches/${run}`, (route) =>
    route.fulfill({ json: { run_id: run, pipeline: "rnaseq", state: started ? "started" : "starting", waiting_for: [], asked_ms: 1 } }),
  );
  await page.goto(`/runs/${run}`);
  await expect(page.locator('[data-field="launch-state"]')).toHaveText("Starting");
  await expect(page.locator('[data-field="launch-starting"]')).toContainText("Do not start it again");
  await expect(page.getByText("Images it needs")).toHaveCount(0);
  started = true;
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded", { timeout: 10_000 });
});

test("the_list_shows_though_its_counts_do_not_arrive", async ({ page }) => {
  await page.route("**/api/v1/runs/counts*", (route) => route.fulfill({ status: 500, json: { error: "cannot count" } }));
  await page.goto("/");
  await expect(page.locator("[data-run]")).toHaveCount(50);
  await expect(page.getByRole("alert")).toHaveText("cannot count");
});
