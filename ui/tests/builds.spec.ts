// Image builds, a process of their own (ARCHITECTURE.md §6.7): the Builds page
// lists them, and a build's page shows its record and its whole log.
import { expect, test } from "@playwright/test";
import { fixture, noBrowserErrors } from "./fixture";

test("the_builds_page_lists_builds_with_how_each_went", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const f = fixture();
  await page.goto("/pipelines");
  await page.getByRole("link", { name: "Image builds" }).click();
  await expect(page).toHaveURL(/\/builds$/);
  const ok = page.locator(`[data-build="${f.builds.ok}"]`);
  await expect(ok.locator('[data-field="build-state"]')).toHaveText("Built");
  await expect(ok).toContainText("toy");
  await expect(ok).toContainText("repeat");
  await expect(ok).toContainText("worker-1");
  const failed = page.locator(`[data-build="${f.builds.failed}"]`);
  await expect(failed.locator('[data-field="build-state"]')).toHaveText("Failed");
  await expect(failed).toContainText("run `pixi lock`");
  expect(errors).toEqual([]);
});

test("the_builds_page_shows_a_builds_log", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const f = fixture();
  await page.goto("/builds");
  await page.locator(`[data-build="${f.builds.failed}"]`).getByRole("link").first().click();
  await expect(page).toHaveURL(new RegExp(`/builds/${f.builds.failed}$`));
  await expect(page.getByRole("heading", { level: 1 })).toContainText("repeat");
  // Its pipeline is a folder, with no page of its own to lead to.
  await expect(page.locator("nav:visible li a[aria-current]")).toHaveText(["Pipelines"]);
  await expect(page.getByRole("navigation", { name: "Breadcrumbs" }).getByRole("link")).toHaveText(["Pipelines", "Builds"]);
  await expect(page.locator('[data-field="build-state"]')).toHaveText("Failed");
  await expect(page.locator('[data-field="build-message"]')).toContainText("run `pixi lock`");
  await expect(page.locator('[data-field="build-host"]')).toHaveText("worker-1");
  await expect(page.locator('[data-field="build-log"]')).toContainText("lock file not up-to-date");
  expect(errors).toEqual([]);
});

test("a_build_of_a_pipeline_in_the_catalog_leads_to_its_images", async ({ page }) => {
  const f = fixture();
  await page.route(`**/api/v1/builds/${f.builds.ok}`, async (route) => {
    const res = await route.fetch();
    const got = await res.json();
    await route.fulfill({ response: res, json: { ...got, build: { ...got.build, pipeline: "wide" } } });
  });
  await page.goto(`/builds/${f.builds.ok}`);
  await page.getByRole("navigation", { name: "Breadcrumbs" }).getByRole("link", { name: "wide" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toContainText("wide");
  await expect(page).toHaveURL(/tab=images$/);
});

test("a_build_that_does_not_exist_says_so", async ({ page }) => {
  await page.goto("/builds/01KCZ3M9Q8T0V7Y4W2N6R5P1HX");
  await expect(page.getByText("There is no build here called 01KCZ3M9Q8T0V7Y4W2N6R5P1HX")).toBeVisible();
});

test("a_launch_whose_build_failed_says_why_on_its_runs_page", async ({ page }) => {
  const errors = noBrowserErrors(page);
  const f = fixture();
  await page.goto(`/runs/${f.launch_whose_build_failed}`);
  await expect(page.locator('[data-field="launch-state"]')).toHaveText("Did not start");
  await expect(page.locator('[data-field="launch-message"]')).toContainText("run `pixi lock`");
  await page.locator('[data-image="elrio-pixi:lock-failed"]').getByRole("link").click();
  await expect(page).toHaveURL(new RegExp(`/builds/${f.builds.failed}$`));
  expect(errors.filter((e) => !e.includes("404"))).toEqual([]);
});

test("a_run_held_by_an_upgrade_says_so_on_its_page", async ({ page }) => {
  // Only an upgrade on AWS holds a run; here the answer is the server's.
  const run = fixture().launch_whose_build_failed;
  await page.route(`**/api/v1/launches/${run}`, (route) =>
    route.fulfill({ json: { run_id: run, pipeline: "rnaseq", state: "waiting", waiting_for: [], asked_ms: 1 } }),
  );
  await page.goto(`/runs/${run}`);
  await expect(page.locator('[data-field="launch-state"]')).toHaveText("Waiting for an upgrade");
  await expect(page.locator('[data-field="launch-upgrade"]')).toContainText("starts by itself once that is done");
  await expect(page.getByText("Images it needs")).toHaveCount(0);
});

test("a_versions_images_are_built_when_asked", async ({ page }) => {
  const errors = noBrowserErrors(page);
  // The build itself is the engine's to test: here the answer is the
  // server's, as it would be once the builds started.
  let asked = "";
  await page.route("**/api/v1/pipelines/count/1.0/builds", async (route) => {
    const count = [{ steps: ["count"], tag: "elrio-pixi:x" }];
    if (route.request().method() === "GET") return route.fulfill({ json: { built: [], missing: count } });
    asked = route.request().method();
    await route.fulfill({ json: { building: count, built: [] } });
  });
  await page.goto("/pipelines/count/1.0");
  // Building says nothing about the steps, so it is apart from them.
  await expect(page.locator('[data-field="images"]')).toHaveText("1 not built yet");
  await expect(page.getByRole("button", { name: "Build images" })).toHaveCount(0);
  await page.locator('[data-field="images"]').getByRole("link").click();
  await expect(page.locator('[data-image-of="count"]')).toContainText("Not built");
  await page.getByRole("button", { name: "Build images" }).click();
  await expect(page.locator('[data-field="build-images-result"]')).toContainText("Building the images of count");
  expect(asked).toBe("POST");
  await page.getByRole("link", { name: "Builds of every pipeline" }).click();
  await expect(page).toHaveURL(/\/builds$/);
  expect(errors).toEqual([]);
});

test("a_build_asked_for_shows_as_it_goes_without_a_reload", async ({ page }) => {
  const errors = noBrowserErrors(page);
  // The server answers before the build is recorded, as the real one does,
  // and an earlier build of the image had failed.
  const count = [{ steps: ["count"], tag: "elrio-pixi:x" }];
  const build = (id: string, state: string) => ({ build: id, tag: "elrio-pixi:x", steps: ["count"], pipeline: "count", version: "1.0", state, asked_ms: 1 });
  const old = build("01KCZ3M9Q8T0V7Y4W2N6R5P1H1", "failed");
  let builds = [old];
  let built = false;
  let asks = 0;
  await page.route("**/api/v1/builds", (route) => {
    asks += 1;
    return route.fulfill({ json: builds });
  });
  await page.route("**/api/v1/pipelines/count/1.0/builds", (route) =>
    route.fulfill({ json: route.request().method() === "GET" ? { built: built ? count : [], missing: built ? [] : count } : { building: count, built: [] } }),
  );
  await page.goto("/pipelines/count/1.0?tab=images");
  const image = page.locator('[data-image-of="count"]');
  const button = page.getByRole("button", { name: "Build images" });
  await expect(image).toContainText("Failed");
  await button.click();
  await expect(image).toContainText("Waiting");
  await expect(button).toHaveCount(0);
  // Still not recorded when the page asks again.
  const before = asks;
  await expect.poll(() => asks).toBeGreaterThan(before + 1);
  await expect(image).toContainText("Waiting");
  builds = [build("01KCZ3M9Q8T0V7Y4W2N6R5P1H2", "building"), old];
  await expect(image).toContainText("Building");
  builds = [build("01KCZ3M9Q8T0V7Y4W2N6R5P1H2", "succeeded"), old];
  built = true;
  await expect(image.getByText("Built", { exact: true })).toBeVisible();
  expect(errors).toEqual([]);
});

test("a_version_without_pixi_steps_has_no_build_button", async ({ page }) => {
  await page.goto("/pipelines/fanout/1.0?tab=images");
  await expect(page.locator('[data-image-of="report"]')).toBeVisible();
  await expect(page.getByRole("button", { name: "Build images" })).toHaveCount(0);
});
