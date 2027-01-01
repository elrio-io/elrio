// A run's page (ARCHITECTURE.md §15): what it is and how it went, the
// failure banner, one row per step, and each step's tasks or details on the
// Steps tab. Real-size runs of 96 samples come from the fixture.
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "@playwright/test";
import { editDetails, fixture, noBrowserErrors, openStep, runAt, runMenu, startRun } from "./fixture";

const row = (name: string) => `[data-step="${name}"]`;

test("steps_change_state_on_an_open_page", async ({ page }) => {
  test.setTimeout(90_000);
  const errors = noBrowserErrors(page);
  const { run, done, release } = await startRun("held");
  await page.goto(`/runs/${run}`);
  await expect(page.locator(row("repeat"))).toHaveAttribute("data-tone", "run");
  release();
  await done;
  // The page follows the run: no reload. Every step runs.
  await expect(page.locator(row("repeat"))).toHaveAttribute("data-tone", "ok", { timeout: 5_000 });
  await expect(page.locator(row("count"))).toHaveAttribute("data-tone", "ok");
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded");
  expect(errors).toEqual([]);
});

test("a_step_that_waits_for_a_table_says_up_to_how_many_tasks_it_may_have", async ({ page }) => {
  test.setTimeout(90_000);
  const errors = noBrowserErrors(page);
  const { run, done, release } = await startRun("parts", true);
  await page.goto(`/runs/${run}`);
  await expect(page.locator(row("each"))).toContainText("up to 50 tasks, once list has made its table");
  release();
  await done;
  // The page follows the run: no reload.
  await expect(page.locator(row("each"))).toContainText("2 of 2 done", { timeout: 5_000 });
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded");
  // A result that took only a value from its row leads back to the table.
  await page.goto(`/runs/${run}/steps/each/p2`);
  await page.locator("a", { hasText: "out.txt" }).first().click();
  const table = page.locator('[data-field="planned-from"]');
  await expect(table).toHaveText("Runs over the table parts, which step list made.");
  await table.getByRole("link").click();
  await expect(page.locator('[data-field="producer-step"]')).toHaveText("list");
  expect(errors).toEqual([]);
});

test("a_run_is_stopped_from_its_page", async ({ page }) => {
  test.setTimeout(90_000);
  const errors = noBrowserErrors(page);
  const { run, done } = await startRun("held");
  await page.goto(`/runs/${run}`);
  const state = page.locator('[data-field="run-state"]');
  await expect(state).toHaveText("Running");
  // Nothing about the run's upkeep comes before its steps until it is asked for.
  await expect(page.locator('[data-field="stop-run"], [data-field="edit-details"]')).toHaveCount(0);
  // It asks first, and changing one's mind stops nothing.
  await page.getByRole("button", { name: "Stop this run" }).click();
  await expect(page.locator('[data-field="stop-run"]')).toContainText("What it has finished is kept");
  await page.getByRole("button", { name: "Let it go on" }).click();
  await expect(page.locator('[data-field="stop-run"]')).toHaveCount(0);
  await expect(state).toHaveText("Running");
  await page.getByRole("button", { name: "Stop this run" }).click();
  await page.getByRole("button", { name: "Stop the run" }).click();
  await done;
  await expect(state).toHaveText("Cancelled");
  await expect(page.locator('[data-field="run-stop"]')).toHaveText("by someone in the web UI");
  await expect(page.locator(row("repeat"))).toContainText("cancelled");
  await expect(page.locator('[data-field="run-tasks"]')).toHaveText("1: 0 done, 1 cancelled");
  await expect(page.getByRole("button", { name: "Stop this run" })).toHaveCount(0);
  await page.getByRole("link", { name: "History" }).click();
  await expect(page.locator("[data-deed]").first()).toContainText("Asked it to stop");
  expect(errors).toEqual([]);
});

test("a_run_that_does_not_stop_says_so", async ({ page }) => {
  test.setTimeout(90_000);
  const { run, done, release } = await startRun("held");
  // As one of an older elrio, which never hears that it should stop.
  const stop = { by: { type: "agent", name: "claude-code" }, approved_by: { type: "operator" }, ts_ms: Date.now() - 5 * 60_000 };
  await page.route(/\/api\/v1\/runs\/[^/]+$/, async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, json: { ...(await response.json()), stop } });
  });
  await page.goto(`/runs/${run}`);
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Stopping");
  await expect(page.locator('[data-field="run-stop"]')).toHaveText("by agent claude-code, approved by a person");
  await expect(page.locator('[data-field="still-stopping"]')).toContainText("older version of elrio");
  await expect(page.getByRole("button", { name: "Stop this run" })).toHaveCount(0);
  release();
  await done;
});

test("a_run_is_cleaned_up_from_its_page", async ({ page }) => {
  test.setTimeout(90_000);
  const errors = noBrowserErrors(page);
  // Files that no other run has: elrio would still show another run's copy.
  const file = join(fixture().pipelines.ok, "spec.json");
  const before = readFileSync(file, "utf8");
  const spec = JSON.parse(before) as { steps: { repeat: { command: { script: string } } } };
  spec.steps.repeat.command.script += `\necho ${Date.now()} >> {outputs.out}`;
  writeFileSync(file, JSON.stringify(spec));
  const { run, done } = await startRun("ok").finally(() => writeFileSync(file, before));
  await done;
  await page.goto(`/runs/${run}`);
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded");
  const chooseCleanUp = async () => {
    await runMenu(page);
    await page.getByRole("button", { name: "Clean up this run" }).click();
  };
  // It says what goes before anything does, and "Keep them" changes nothing.
  await chooseCleanUp();
  const asks = page.locator('[data-field="clean-up-run"]');
  await expect(asks.locator('[data-cleans="repeat.out"]')).toContainText("1 file");
  await expect(asks.locator('[data-cleans="count.out"]')).toHaveCount(0);
  await expect(asks).toContainText("can't be got back");
  await expect(asks).not.toContainText("folder");
  await page.getByRole("button", { name: "Keep them" }).click();
  await expect(asks).toHaveCount(0);
  await expect(page.locator('[data-field="run-cleanup"]')).toHaveCount(0);
  // A folder goes with everything in it, so it says that first.
  const preview = "**/api/v1/runs/*/clean-up";
  await page.route(preview, async (route) => {
    const response = await route.fetch();
    const answer = (await response.json()) as { parts: { folder: boolean }[] };
    for (const part of answer.parts) part.folder = true;
    await route.fulfill({ response, json: answer });
  });
  await page.reload();
  await chooseCleanUp();
  await expect(asks.locator('[data-cleans="repeat.out"]')).toContainText("a whole folder");
  await expect(asks).toContainText("with any file in it that no step read");
  await page.unroute(preview);
  await page.reload();
  await chooseCleanUp();
  await page.getByRole("button", { name: "Delete these files" }).click();
  await expect(page.locator('[data-field="run-cleanup"]')).toContainText("by someone in the web UI: 3 files deleted");
  await expect(page.locator('[data-field="run-facts"]')).toContainText("Cleaned up");
  // Its end result stays, and the files between its steps say they are gone.
  await page.getByRole("link", { name: "Results" }).click();
  await expect(page.locator('[data-field="results"]').getByRole("link", { name: /^Download/ })).toHaveCount(1);
  const between = page.locator('[data-field="files-between"]');
  await expect(between.getByText("Deleted")).toHaveCount(2);
  await expect(page.locator('[data-field="cleaned-up"]')).toBeVisible();
  // Each one's page still says what made it.
  await between.getByRole("link", { name: "repeated.txt" }).click();
  await expect(page.getByText(/was deleted when TOY\S* was cleaned up/)).toBeVisible();
  await expect(page.locator('[data-field="producer-step"]').first()).toHaveText("repeat");
  await expect(page.locator('[data-field="download"]')).toHaveCount(0);
  await page.goBack();
  await page.getByRole("link", { name: "History" }).click();
  await expect(page.locator("[data-deed]").first()).toContainText("Cleaned it up");
  // Once is enough.
  await runMenu(page);
  await expect(page.getByRole("button", { name: "Clean up this run" })).toHaveCount(0);
  // The browser logs the one answer that says the file is gone.
  expect(errors.filter((e) => !e.includes("404"))).toEqual([]);
});

test("a_finished_run_and_a_server_that_only_reads_offer_no_stop", async ({ page }) => {
  test.setTimeout(90_000);
  await page.goto(`/runs/${runAt("ok")}`);
  // Nothing on the page shows that it has heard what this server allows.
  // "Edit details", which only that answer brings, says when to look.
  await editDetails(page);
  await expect(page.getByRole("button", { name: "Stop this run" })).toHaveCount(0);
  const { run, done, release } = await startRun("held");
  await page.route("**/api/v1/permissions", async (route) => {
    const response = await route.fetch();
    const answer = await response.json();
    await route.fulfill({ response, json: { ...answer, can: [...(answer.can ?? []), "title-run"] } });
  });
  await page.goto(`${fixture().url_no_launch}/runs/${run}`);
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Running");
  await editDetails(page);
  await expect(page.getByRole("button", { name: "Stop this run" })).toHaveCount(0);
  release();
  await done;
});

test("a_run_that_has_yet_to_start_is_stopped_from_its_page", async ({ page }) => {
  const run = "01K00000000000000000000000";
  let stopped = false;
  const launch = () => ({
    run_id: run,
    pipeline: "rnaseq",
    state: stopped ? "stopped" : "waiting",
    waiting_for: [],
    asked_ms: Date.now(),
    ...(stopped ? { stopped_by: { type: "web_page" } } : {}),
  });
  await page.route(`**/api/v1/launches/${run}`, (route) => route.fulfill({ json: launch() }));
  await page.route(`**/api/v1/runs/${run}/stop`, (route) => {
    stopped = true;
    return route.fulfill({ json: { run_id: run, number: null } });
  });
  await page.goto(`/runs/${run}`);
  await expect(page.locator('[data-field="launch-state"]')).toHaveText("Waiting for an upgrade");
  await page.getByRole("button", { name: "Stop this run" }).click();
  await expect(page.locator('[data-field="stop-run"]')).toContainText("It has not started, and then never does");
  await page.getByRole("button", { name: "Stop the run" }).click();
  await expect(page.locator('[data-field="launch-state"]')).toHaveText("Stopped");
  await expect(page.locator('[data-field="launch-stopped"]')).toHaveText("Stopped by someone in the web UI before it started. Nothing ran.");
});

test("a_run_of_96_rows_shows_each_step_as_one_row", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  const errors = noBrowserErrors(page);
  await page.goto(`/runs/${fixture().runs.wide_ok}`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(`${fixture().numbers.wide_ok} · wide 1.0`);
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded");
  await expect(page.locator("[data-step]")).toHaveCount(3);
  await expect(page.locator(row("trim"))).toContainText("96 of 96 done");
  await expect(page.locator(`${row("trim")} [role="progressbar"]`)).toHaveAttribute("aria-valuenow", "96");
  await expect(page.locator(row("merge"))).toContainText("succeeded");
  // In the order they ran.
  const order = await page.locator("[data-step]").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-step")));
  expect(order).toEqual(["trim", "quant", "merge"]);
  await expect(page.locator('[data-field="run-tasks"]')).toHaveText("193, all done");
  expect(errors).toEqual([]);
});

test("a_failed_run_lists_each_failed_task_with_its_reason", async ({ page }) => {
  const run = fixture().runs.wide_failed;
  await page.goto(`/runs/${run}`);
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Failed");
  await expect(page.locator('[data-field="run-tasks"]')).toHaveText("193: 189 done, 3 failed, 1 not run");
  const banner = page.locator('[data-field="failures"]');
  await expect(banner).toContainText("3 tasks failed in quant, so merge did not run");
  const rows = banner.locator("[data-failed]");
  await expect(rows).toHaveCount(3);
  await expect(rows.first()).toContainText("exited with code 3");
  await expect(rows.first().getByRole("link", { name: "SRX1603405_heart_rep2" })).toHaveAttribute(
    "href",
    `/runs/${runAt("wide_failed")}/steps/quant/SRX1603405_heart_rep2`,
  );
  await expect(page.locator(row("quant"))).toContainText("93 done · 3 failed");
  await expect(page.locator(row("quant"))).toHaveAttribute("data-tone", "bad");
  await expect(page.locator(row("merge"))).toContainText("not run");
});

test("the_steps_tab_lists_a_steps_tasks_and_filters_them_by_state", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  const errors = noBrowserErrors(page);
  await page.goto(`/runs/${runAt("wide_failed")}?tab=steps`);
  // The step with failures is chosen already, and they come first.
  const details = page.locator('[data-field="step-details"]');
  await expect(details).toHaveAttribute("data-chosen", "quant");
  const tasks = details.locator("[data-task]");
  await expect(tasks).toHaveCount(96);
  await expect(tasks.first()).toContainText("SRX1603405_heart_rep2");
  await expect(tasks.first()).toContainText("exited with code 3");
  expect(await details.evaluate((el) => el.scrollHeight > el.clientHeight + 10)).toBe(true);
  await details.getByRole("button", { name: "Failed 3" }).click();
  await expect(tasks).toHaveCount(3);
  await details.getByRole("button", { name: "Done 93" }).click();
  await expect(tasks).toHaveCount(93);
  await expect(details.locator('[data-field="step-tasks"]')).toHaveText("93 done · 3 failed, one per row");
  // Another step takes its place, with every task, and has an address.
  await page.locator('[data-node="steps.trim"]').click();
  await expect(page).toHaveURL(/\?tab=steps&step=trim$/);
  await expect(details).toHaveAttribute("data-chosen", "trim");
  await expect(tasks).toHaveCount(96);
  // One that did not run says why, and has no tasks to list.
  await page.locator('[data-node="steps.merge"]').click();
  await expect(details.locator('[data-field="step-tasks"]')).toHaveText("not run: quant failed");
  await expect(tasks).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("a_runs_graph_shows_how_each_step_went", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto(`/runs/${runAt("wide_failed")}?tab=steps`);
  const node = (step: string) => page.locator(`[data-node="steps.${step}"]`);
  await expect(node("trim")).toHaveAttribute("data-tone", "ok");
  await expect(node("trim")).toContainText("96 of 96 done");
  await expect(node("quant")).toHaveAttribute("data-tone", "bad");
  await expect(node("quant")).toContainText("93 done · 3 failed");
  await expect(node("merge")).toHaveAttribute("data-tone", "wait");
  // On a phone the same is a list.
  await page.setViewportSize({ width: 390, height: 800 });
  await expect(node("quant")).toBeHidden();
  await expect(page.locator('[data-step-item="quant"]')).toContainText("93 done · 3 failed");
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(390);
});

test("a_runs_facts_have_labels_and_leave_out_what_it_does_not_have", async ({ page }) => {
  const labels = () => page.locator('[data-field="run-facts"] dt').allTextContents();
  await page.goto(`/runs/${runAt("fanout")}`);
  await expect(page.locator('[data-field="run-analysis"]')).toHaveText("Batch 3 quantification");
  expect(await labels()).toEqual(["Pipeline", "Project", "Analysis", "Started", "Took", "Tasks"]);
  await page.goto(`/runs/${runAt("wide_ok")}`);
  await expect(page.locator('[data-field="run-started"]')).toHaveText(/^\d+ \w+ \d{4}, \d\d:\d\d, by a person$/);
  expect(await labels()).toEqual(["Pipeline", "Started", "Took", "Tasks"]);
  await page.locator('[data-field="run-pipeline"]').getByRole("link").click();
  await expect(page).toHaveURL(/\/pipelines\/wide\/1\.0$/);
});

test("each_part_of_a_runs_page_has_its_own_address", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const part = (name: string) => page.getByRole("navigation", { name: "Parts of this run" }).getByRole("link", { name });
  await page.goto(`/runs/${runAt("wide_ok")}`);
  await expect(part("Overview")).toHaveAttribute("aria-current", "page");
  await part("Inputs").click();
  await expect(page).toHaveURL(/\/runs\/wide-\d+\?tab=inputs$/);
  await expect(page.locator("[data-step]")).toHaveCount(0);
  await expect(page.locator('[data-field="samplesheets"]')).toContainText(".csv");
  await expect(page.locator('[data-field="source"]')).toContainText("The folder /");
  await expect(page.locator('[data-field="run-id"]')).toHaveText(fixture().runs.wide_ok ?? "");
  await part("History").click();
  await expect(page.locator("[data-deed]")).toHaveText([/a person\s*Started the run$/]);
  await page.goBack();
  await expect(page.locator('[data-field="went-in"]')).toBeVisible();
  // A row of the overview leads to its step, also from the run ID's address.
  await page.goto(`/runs/${fixture().runs.wide_ok}?tab=steps&step=merge`);
  await expect(page).toHaveURL(/\/runs\/wide-\d+\?tab=steps&step=merge$/);
  await expect(page.locator('[data-field="step-details"]')).toHaveAttribute("data-chosen", "merge");
  expect(errors).toEqual([]);
});

test("a_runs_address_is_copied_or_shown", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto(`/runs/${runAt("wide_ok")}?tab=inputs`);
  const copy = page.getByRole("button", { name: "Copy the run's address" });
  await runMenu(page);
  // The menu closes with Escape, and gives the focus back.
  await page.keyboard.press("Escape");
  await expect(copy).toHaveCount(0);
  await expect(page.getByRole("button", { name: "More" })).toBeFocused();
  await runMenu(page);
  await copy.click();
  await expect(page.getByText("Copied the run's address.")).toBeVisible();
  const address = `${new URL(page.url()).origin}/runs/${runAt("wide_ok")}`;
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(address);
  // Over plain http:// on another computer, a browser has no clipboard.
  await page.evaluate(() => Object.defineProperty(navigator, "clipboard", { value: undefined }));
  await runMenu(page);
  await copy.click();
  await expect(page.getByText(`It is ${address}`)).toBeVisible();
});

test("fanned_out_steps_are_grouped", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.fanout}`);
  await expect(page.locator(row("count"))).toContainText("3 of 3 done");
  // A step run once has no list of tasks.
  await expect(page.locator(row("report"))).toContainText("once");
  const count = await openStep(page, "count");
  for (const sample of ["alpha", "beta", "gamma"]) {
    await expect(count.locator(`[data-task="${sample}"]`)).toContainText("succeeded");
  }
  await page.locator('[data-step-item="report"]').getByRole("button").click();
  await expect(page.locator('[data-field="step-details"][data-chosen="report"]')).toBeVisible();
  await expect(page.locator("[data-task]")).toHaveCount(0);
});

test("a_failed_step_shows_why", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.failed}`);
  // Once in the message, and not again below it.
  const banner = page.locator('[data-field="failures"]');
  await expect(banner).toContainText("count failed");
  await expect(banner).toContainText("exited with code 3");
  await expect(banner).not.toContainText("a step failed");
  // The failed step is chosen already, with its details.
  await page.getByRole("link", { name: "Steps", exact: true }).click();
  const count = page.locator('[data-field="step-details"]');
  await expect(count.locator('[data-field="state"]')).toHaveText("failed");
  await expect(count.locator('[data-field="reason"]')).toHaveText("exited with code 3");
  await expect(count.locator('[data-field="stderr"]')).toContainText("could not read the counts");
});
test("a_running_steps_memory_is_shown_against_its_request", async ({ page }) => {
  test.setTimeout(90_000);
  const { run, done, release } = await startRun("held");
  // A plain process is measured only when it ends, so the stream is given
  // the reading a container on a Linux worker sends: 600 MB of 1,000 MB.
  await page.route("**/api/v1/runs/*/events", async (route) => {
    const view = (await (await fetch(`${fixture().url}/api/v1/runs/${run}`)).json()) as {
      steps: Record<string, { attempts: { id: string }[] }>;
    };
    const attempt = view.steps["repeat"]?.attempts.at(-1)?.id;
    const reading = {
      step: "repeat",
      reading: {
        attempt,
        seq: 99,
        ts_ms: Date.now(),
        reading: {
          elapsed_ms: 5000,
          memory_bytes: { accuracy: "exact", value: 600 * 2 ** 20 },
          memory_peak_bytes: { accuracy: "exact", value: 600 * 2 ** 20 },
        },
        requested: { cpus: 1, memory_mb: 1000 },
      },
    };
    await route.fulfill({
      status: 200,
      headers: { "content-type": "text/event-stream" },
      body: `event: reading\ndata: ${JSON.stringify(reading)}\n\n`,
    });
  });
  await page.goto(`/runs/${run}?tab=steps`);
  // The running step is chosen already.
  const repeat = page.locator('[data-field="step-details"][data-chosen="repeat"]');
  await expect(repeat.locator('[data-field="state"]')).toHaveText("running");
  await expect(repeat.locator('[data-field="memory"]')).toHaveText("memory 600 MB of 1,000 MB");
  // The page asks again and again, so an answer may be on its way.
  await page.unrouteAll({ behavior: "wait" });
  release();
  await done;
});

test("a_running_steps_memory_leaves_out_file_cache", async ({ page }) => {
  test.setTimeout(90_000);
  const { run, done, release } = await startRun("held");
  // A container on a Linux worker reading a big file: 1,950 MB counted
  // against it, of which only 210 MB is memory in use.
  await page.route("**/api/v1/runs/*/events", async (route) => {
    const view = (await (await fetch(`${fixture().url}/api/v1/runs/${run}`)).json()) as {
      steps: Record<string, { attempts: { id: string }[] }>;
    };
    const attempt = view.steps["repeat"]?.attempts.at(-1)?.id;
    const reading = {
      step: "repeat",
      reading: {
        attempt,
        seq: 99,
        ts_ms: Date.now(),
        reading: {
          elapsed_ms: 5000,
          memory_bytes: { accuracy: "exact", value: 1950 * 2 ** 20 },
          memory_peak_bytes: { accuracy: "exact", value: 1950 * 2 ** 20 },
          memory_in_use_bytes: { accuracy: "sampled", value: 210 * 2 ** 20 },
          memory_in_use_peak_bytes: { accuracy: "sampled", value: 210 * 2 ** 20 },
        },
        requested: { cpus: 1, memory_mb: 2000 },
      },
    };
    await route.fulfill({
      status: 200,
      headers: { "content-type": "text/event-stream" },
      body: `event: reading\ndata: ${JSON.stringify(reading)}\n\n`,
    });
  });
  await page.goto(`/runs/${run}?tab=steps`);
  // The running step is chosen already.
  const repeat = page.locator('[data-field="step-details"][data-chosen="repeat"]');
  await expect(repeat.locator('[data-field="state"]')).toHaveText("running");
  await expect(repeat.locator('[data-field="memory"]')).toHaveText("memory 210 MB of 2,000 MB (1,950 MB with file cache)");
  // The page asks again and again, so an answer may be on its way.
  await page.unrouteAll({ behavior: "wait" });
  release();
  await done;
});

test("a_running_step_without_a_reading_says_so", async ({ page }) => {
  test.setTimeout(90_000);
  const { run, done, release } = await startRun("held");
  await page.goto(`/runs/${run}?tab=steps`);
  // Never "?": a figure, the peak, or what the step asked for.
  await expect(page.locator('[data-chosen="repeat"] [data-field="memory"]')).toHaveText(
    /^(memory \d+ MB of 100 MB|peak memory \d+ MB of 100 MB|memory not measured yet \(asked for 100 MB\))$/,
    { timeout: 20_000 },
  );
  release();
  await done;
});

test("a_lost_run_says_where_it_ran", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.lost}`);
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Lost");
  const lost = page.locator('[data-field="lost"]');
  await expect(lost).toContainText("orchestrator stopped before it finished");
  await expect(lost).toContainText("orchestrator-1");
  await expect(lost).toContainText("last seen");
});

test("the_run_page_says_interrupted_while_a_run_waits", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.interrupted}`);
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Interrupted");
  const waits = page.locator('[data-field="interrupted"]');
  await expect(waits).toContainText("on orchestrator-2, was last seen");
  await expect(waits).toContainText(/waits until .+ for another to take it over/);
  await expect(page.locator('[data-field="run-taken-over"]')).toContainText("on orchestrator-2, after orchestrator-1 went silent");
  // It has not ended: it can be stopped, and nothing says what to do next.
  await expect(page.getByRole("button", { name: "Stop this run" })).toBeVisible();
  await expect(page.locator('[data-field="lost"]')).toHaveCount(0);
  await page.goto("/?status=interrupted");
  await expect(page.locator("[data-run]")).toHaveCount(1);
  await expect(page.locator('[data-run] [data-field="state"]')).toHaveText("Interrupted");
});

test("a_run_that_missed_inputs_names_them_and_the_steps_that_failed", async ({ page }) => {
  // The history is the engine's to make; here the answer is the server's.
  const gone = { type: "gone", message: "no such object" };
  await page.route(/\/api\/v1\/runs\/[^/?]+$/, async (route) => {
    const res = await route.fetch();
    const view = await res.json();
    view.inputs = { ...view.inputs, failed: { "samples/a/reads/0": gone, "samples/c/reads/0": gone } };
    view.reason = { type: "inputs", failed: ["samples/a/reads/0", "samples/c/reads/0"], steps: ["quant"] };
    // Two steps of their own, one after the other, that the first input stops.
    const left = { ...view.steps.merge, key: null, attempts: [], state: "skipped" };
    view.steps.align = { ...left, name: "align", group: "align", skipped: { type: "input_failed", source: "samples/a/reads/0" } };
    view.steps.sort = { ...left, name: "sort", group: "sort", skipped: { type: "upstream_skipped", upstream: "align" } };
    await route.fulfill({ response: res, json: view });
  });
  await page.goto(`/runs/${fixture().runs.wide_failed}`);
  await expect(page.locator('[data-field="run-reason"]')).toHaveText(
    "2 inputs could not be copied: samples/a/reads/0, samples/c/reads/0; a step failed: quant",
  );
  await expect(page.getByText("Input samples/a/reads/0 could not be copied: it no longer exists")).toBeVisible();
  // What the failed step stopped, and what the input did, are told apart.
  await expect(page.locator('[data-field="failures"]')).toContainText("3 tasks failed in quant, so merge did not run");
  await expect(page.locator(row("merge"))).toContainText("not run: quant failed");
  for (const step of ["align", "sort"]) {
    await expect(page.locator(row(step))).toContainText("not run: input samples/a/reads/0 could not be copied");
  }
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("a_run_that_goes_on_without_an_input_says_what_is_left", async ({ page }) => {
  // Three samples: one is trimmed, and the reads of the others are gone.
  const gone = { type: "gone", message: "no such object" };
  let state = "running";
  let failed: Record<string, unknown> = { "samples/b/reads/0": gone };
  await page.route(/\/api\/v1\/runs\/[^/?]+$/, async (route) => {
    const res = await route.fetch();
    const view = await res.json();
    const trims = Object.values(view.steps as Record<string, { group: string; name: string }>)
      .filter((s) => s.group === "trim")
      .slice(0, 3)
      .map((s, i) => (i ? { ...s, attempts: [], state: "skipped", skipped: { type: "input_failed", source: "samples/b/reads/0" } } : s));
    view.steps = Object.fromEntries(trims.map((s) => [s.name, s]));
    view.planned = [
      { name: "trim", per_row: true, tasks: 3 },
      { name: "index", per_row: false, tasks: 1 },
    ];
    view.order = ["trim"];
    view.state = state;
    view.inputs = { ...view.inputs, total: 3, copied: 1, retrying: {}, failed };
    await route.fulfill({ response: res, json: view });
  });
  await page.goto(`/runs/${fixture().runs.wide_ok}`);
  await expect(page.getByText("Copying inputs: 1 of 3")).toBeVisible();
  await expect(page.locator(row("trim"))).toContainText("1 done · 2 not run");
  // Those that were left out are not still to come.
  await expect(page.getByText("1 to come", { exact: true })).toBeVisible();
  await expect(page.getByText("2 not run", { exact: true })).toBeVisible();
  // Nothing is being copied once the last one has failed too.
  failed = { ...failed, "samples/c/reads/0": gone };
  await page.reload();
  await expect(page.getByText("Input samples/c/reads/0 could not be copied")).toBeVisible();
  await expect(page.getByText("Copying inputs")).toHaveCount(0);
  // At the end, nothing is still to come.
  state = "failed";
  await page.reload();
  await expect(page.getByText("3 not run", { exact: true })).toBeVisible();
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("a_run_opened_by_its_id_stays_on_the_page_as_its_address_becomes_its_name", async ({ page }) => {
  const { reused } = fixture().runs;
  // The page asks again under the name, and that answer can take a while.
  let release = () => {};
  const held = new Promise<void>((done) => (release = done));
  await page.route(new RegExp(`/api/v1/runs/${runAt("reused")}$`), async (route) => {
    await held;
    await route.continue();
  });
  await page.goto(`/runs/${reused}`);
  await expect(page).toHaveURL(new RegExp(`/runs/${runAt("reused")}$`));
  await expect(page.locator(row("repeat"))).toBeVisible();
  release();
  await expect(page.locator(row("repeat"))).toBeVisible();
});

test("a_reused_step_says_where_it_came_from", async ({ page }) => {
  const { reused, ok } = fixture().runs;
  await page.goto(`/runs/${reused}`);
  // In the order they run in, though none ran here.
  await expect(page.locator(row("repeat"))).toBeVisible();
  const order = await page.locator("[data-step][data-tone]").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-step")));
  expect(order).toEqual(["repeat", "transform", "count"]);
  const repeat = await openStep(page, "repeat");
  await expect(repeat).toContainText("reused");
  // By the name that the run has everywhere else.
  const number = fixture().numbers.ok ?? "";
  await expect(repeat).toContainText(`from ${number}`);
  await expect(page.locator('[data-field="reuse-from"]')).toHaveText(`steps from ${number}`);
  await expect(page.getByText(ok)).toHaveCount(0);
});

test("a_run_that_no_worker_machine_can_start_for_says_why", async ({ page }) => {
  // Only AWS refuses a machine; here the answer is the server's.
  // The page moves on to the run's number, so any run's address.
  let refused = false;
  await page.route(/\/api\/v1\/runs\/[^/?]+$/, async (route) => {
    const res = await route.fetch();
    const view = await res.json();
    view.state = "running";
    view.inputs = { ...view.inputs, total: 2, copied: 0, waiting_for_worker: 2 };
    if (refused) view.no_workers = "AWS starts no worker machine: this AWS account is not allowed enough processors for one (8).";
    await route.fulfill({ response: res, json: view });
  });
  await page.clock.install();
  await page.goto(`/runs/${fixture().runs.wide_ok}`);
  await expect(page.locator('[data-field="inputs-waiting"]')).toContainText("waiting for a worker");
  // AWS says no a little later, which is nothing in the run's history.
  refused = true;
  await page.clock.runFor(31_000);
  await expect(page.locator('[data-field="no-workers"]')).toContainText("not allowed enough processors");
  // It no longer says that a machine is starting.
  await expect(page.locator('[data-field="inputs-waiting"]')).toHaveCount(0);
  // The page asks again by itself: a request still open must not fail the
  // next test.
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("steps_that_have_not_started_are_listed_from_the_start", async ({ page }) => {
  test.setTimeout(90_000);
  const errors = noBrowserErrors(page);
  const { run, done, release } = await startRun("held", true);
  await page.goto(`/runs/${run}`);
  const names = () => page.locator("[data-step][data-tone]").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-step")));
  await expect(page.locator(row("repeat"))).toHaveAttribute("data-tone", "run");
  // Polled: the page loads once more when it moves on to the run's number.
  await expect.poll(names).toEqual(["repeat", "transform", "count"]);
  await expect(page.locator(row("count"))).toContainText("not started yet");
  await expect(page.locator('[data-field="run-tasks"]')).toHaveText("3: 0 done");
  // The list of runs counts them too.
  await page.goto("/");
  const listed = page.locator("[data-run]").first();
  await expect(listed).toContainText("0 of 3 tasks, 1 running");
  release();
  await done;
  await expect(listed).toContainText("Succeeded");
  expect(errors).toEqual([]);
});

test("the_step_that_is_open_stays_while_the_run_goes_on", async ({ page }) => {
  let later = false;
  await page.route(/\/api\/v1\/runs\/[^/?]+$/, async (route) => {
    const res = await route.fetch();
    const view = await res.json();
    view.state = "running";
    view.steps.merge.state = later ? "committed" : "running";
    if (later) Object.values(view.steps as Record<string, { group: string; state: string }>).find((s) => s.group === "trim")!.state = "failed";
    await route.fulfill({ response: res, json: view });
  });
  await page.goto(`/runs/${runAt("wide_ok")}?tab=steps`);
  const details = page.locator('[data-field="step-details"]');
  await expect(details).toHaveAttribute("data-chosen", "merge");
  // Nobody pressed anything, so a failure elsewhere doesn't take its place.
  later = true;
  await expect(page.locator('[data-node="steps.trim"]')).toContainText("1 failed", { timeout: 40_000 });
  await expect(details).toHaveAttribute("data-chosen", "merge");
  // Whoever opens the page now sees the failure first.
  await page.reload();
  await expect(details).toHaveAttribute("data-chosen", "trim");
});

test("a_step_says_how_many_of_its_rows_are_still_to_come", async ({ page }) => {
  // Early in a run of 96 samples: 10 trimmed, 2 being trimmed.
  let state = "running";
  await page.route(/\/api\/v1\/runs\/[^/?]+$/, async (route) => {
    const res = await route.fetch();
    const view = await res.json();
    const trims = Object.values(view.steps as Record<string, { group: string; state: string }>).filter((s) => s.group === "trim");
    trims.slice(10, 12).forEach((s) => (s.state = state === "running" ? "running" : "cancelled"));
    view.steps = Object.fromEntries(trims.slice(0, 12).map((s) => [(s as unknown as { name: string }).name, s]));
    view.order = ["trim"];
    view.state = state;
    await route.fulfill({ response: res, json: view });
  });
  await page.goto(`/runs/${fixture().runs.wide_ok}`);
  await expect(page.locator(row("trim"))).toContainText("10 done · 2 running · 84 to start");
  await expect(page.locator(`${row("trim")} [role="progressbar"]`)).toHaveAttribute("aria-valuemax", "96");
  await expect(page.locator(row("quant"))).toContainText("not started yet");
  await expect(page.locator(row("quant"))).toContainText("once per row");
  await expect(page.locator('[data-field="run-tasks"]')).toHaveText("193: 10 done");
  // One that was stopped does not promise that they will.
  state = "cancelled";
  await page.reload();
  await expect(page.locator(row("trim"))).toContainText("10 done · 2 cancelled · 84 did not start");
  await expect(page.locator(row("merge"))).toContainText("did not start");
  await page.unrouteAll({ behavior: "ignoreErrors" });
});

test("a_failed_run_says_how_to_carry_on", async ({ page }) => {
  await page.goto(`/runs/${runAt("wide_failed")}`);
  await expect(page.locator('[data-field="what-next"]')).toHaveText(
    /^Run again opens the form with the same inputs, and runs every step\. To keep the steps that finished, ask your agent to resume this run, or type elrio run wide@1\.0 … --resume WIDE-\d+ with the same inputs\.$/,
  );
  await expect(page.getByRole("link", { name: "Run again" })).toHaveAttribute("href", /\/pipelines\/wide\/1\.0\/start\?like=wide-\d+$/i);
  // A run that got to its end needs none of it.
  await page.goto(`/runs/${runAt("wide_ok")}`);
  await expect(page.locator('[data-field="run-state"]')).toHaveText("Succeeded");
  await expect(page.locator('[data-field="what-next"]')).toHaveCount(0);
});

test("editing_details_keeps_what_somebody_else_changed_meanwhile", async ({ page, request }) => {
  test.setTimeout(60_000);
  const { run, done, release } = await startRun("held");
  await page.goto(`/runs/${run}`);
  await editDetails(page);
  await expect(page.getByLabel("Title")).toHaveValue("");
  const named = await request.post(`${fixture().url}/api/v1/runs/${run}/title`, { data: { title: "Named by Sam", by: { type: "operator" } } });
  expect(named.ok()).toBe(true);
  await expect(page.locator('[data-field="run-title"]')).toHaveText("Named by Sam", { timeout: 10_000 });
  await page.getByLabel("Project").selectOption("ATLAS");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.locator('[data-field="run-project"]')).toBeVisible();
  await page.reload();
  await expect(page.locator('[data-field="run-title"]')).toHaveText("Named by Sam");
  release();
  await done;
});

test("a_step_with_no_rows_to_run_for_says_so", async ({ page }) => {
  await page.route(/\/api\/v1\/runs\/[^/?]+$/, async (route) => {
    const response = await route.fetch();
    const view = (await response.json()) as { planned?: object[] };
    await route.fulfill({ response, json: { ...view, planned: [...(view.planned ?? []), { name: "tumours", per_row: true }] } });
  });
  await page.goto(`/runs/${runAt("wide_ok")}`);
  await expect(page.locator(row("tumours"))).toContainText("no rows to run for");
});
