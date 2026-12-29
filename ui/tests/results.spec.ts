// What a run made and what went into it, on its page and on each file's.
import { expect, test, type Page } from "@playwright/test";
import { fixture, noBrowserErrors } from "./fixture";

/** Opens one of the results of the run that made one of each kind. */
async function open(page: Page, name: string) {
  await page.goto("/runs/plots-1");
  await page.locator('[data-field="results"]').getByRole("link", { name, exact: true }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(name.replace("/", ""));
}

test("a_runs_page_lists_its_end_results_by_their_file_names", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/runs/plots-1");
  const results = page.locator('[data-field="results"]');
  const files = results.locator("[data-result]");
  // `model.rds` is not among them: the next step read it.
  await expect(files).toHaveCount(4);
  await expect(results.getByRole("link", { name: "model.rds" })).toHaveCount(0);
  await expect(files.first()).toContainText("draw");
  await results.getByText("Every file 5").click();
  await expect(files).toHaveCount(5);
  await expect(results.getByRole("link", { name: "model.rds", exact: true })).toBeVisible();
  const [download] = await Promise.all([page.waitForEvent("download"), results.getByRole("link", { name: "Download volcano.png" }).click()]);
  expect(download.suggestedFilename()).toBe("volcano.png");
  expect(errors).toEqual([]);
});

test("a_run_that_failed_lists_no_end_results", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.failed}`);
  await expect(page.locator("[data-step]").first()).toBeVisible();
  await expect(page.locator('[data-field="results"]')).toHaveCount(0);
});

test("a_runs_page_says_what_went_into_it", async ({ page }) => {
  await page.goto("/runs/plots-1");
  const wentIn = page.locator('[data-field="went-in"]');
  await expect(wentIn.locator('[data-source="genes"]')).toContainText("data/genes.csv");
  await expect(wentIn.locator('[data-source="genes"]')).toContainText("23.9 KiB");
  await expect(wentIn.locator('[data-went-in="fit"]')).toContainText("contrast = treated-control");
  await expect(wentIn.locator('[data-went-in="fit"]')).toContainText("padj = 0.05");
  await expect(wentIn.locator('[data-went-in="fit"] [data-field="software"]')).toHaveText(/without a container/);
  // An input's page says which run it went into, and calls it by its name.
  await wentIn.locator('[data-source="genes"] a').click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("genes.csv");
});

test("a_step_that_ran_in_a_container_names_its_image", async ({ page }) => {
  const digest = `sha256:${"ab".repeat(32)}`;
  await page.route(/\/api\/v1\/runs\/plots-1$/, async (route) => {
    const response = await route.fetch();
    const view = (await response.json()) as { steps: Record<string, { program: unknown }> };
    if (view.steps["fit"]) view.steps["fit"].program = { type: "container", image_digest: digest, image: "biocontainers/salmon:1.10.3", platform: "linux/amd64" };
    await route.fulfill({ response, json: view });
  });
  await page.goto("/runs/plots-1");
  const software = page.locator('[data-went-in="fit"] [data-field="software"]');
  await expect(software).toHaveText("biocontainers/salmon:1.10.3 · image abababababab · linux/amd64");
  await expect(software.getByTitle(digest)).toBeVisible();
});

test("a_picture_is_shown", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await open(page, "volcano.png");
  const picture = page.locator('[data-field="picture"]');
  // It is 2 pixels wide: the browser really decoded it.
  await expect.poll(() => picture.evaluate((i: HTMLImageElement) => i.naturalWidth)).toBe(2);
  expect(errors).toEqual([]);
});

test("a_table_is_shown_in_columns_with_its_quotes_read", async ({ page }) => {
  await open(page, "genes.csv");
  const table = page.locator('[data-field="table"]');
  await expect(table.locator("th")).toHaveText(["gene", "description", "log2fc", "padj"]);
  await expect(table.locator("tbody tr").first().locator("td")).toHaveText(["Pla1", 'lipase, "PLA1" family', "2.5", "0.001"]);
  await expect(table.locator("tbody tr")).toHaveCount(1_000);
  await expect(page.locator('[data-field="table-more"]')).toContainText("Only the first 1,000 rows are shown");
  await page.getByText("Text", { exact: true }).click();
  await expect(page.locator('[data-field="text"]')).toContainText('Pla1,"lipase, ""PLA1"" family",2.5,0.001');
});

test("a_report_draws_but_reaches_neither_elrio_nor_the_internet", async ({ page }) => {
  // Whatever the report gets an answer to. The website is played here, so
  // that a request which got out would show.
  const sent: string[] = [];
  await page.route("https://example.com/**", async (route) => {
    sent.push(route.request().url());
    await route.fulfill({ contentType: "text/html", body: "got out", headers: { "access-control-allow-origin": "*" } });
  });
  page.on("response", (r) => {
    if (r.frame() !== page.mainFrame() && !r.url().endsWith("/view")) sent.push(r.url());
  });
  await open(page, "report.html");
  const report = page.frameLocator('[data-field="report"]');
  await expect(report.locator("#chart")).toHaveText("chart drawn by code");
  await expect(report.locator("#done")).toBeVisible();
  for (const what of ["cookie", "storage", "page", "elrio", "elsewhere", "picture", "window", "top"]) {
    await expect(report.locator(`#${what}`)).toHaveText("refused");
  }
  expect(sent).toEqual([]);
  // The page around it stands, and the report can't leave for a website
  // with what it holds in the address.
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("report.html");
  const frame = page.frames().find((f) => f !== page.mainFrame());
  await frame?.evaluate(() => {
    location.href = "https://example.com/?results=secret";
  });
  await page.waitForTimeout(500);
  expect(sent).toEqual([]);
});

test("a_report_can_fill_the_window_and_go_back", async ({ page }) => {
  await open(page, "report.html");
  const frame = page.locator('[data-field="report"]');
  await page.getByRole("button", { name: "Fill the window" }).click();
  await expect.poll(async () => (await frame.boundingBox())?.width).toBe(page.viewportSize()?.width);
  await page.getByRole("button", { name: "Back to the page" }).click();
  await expect.poll(async () => (await frame.boundingBox())?.width).toBeLessThan(page.viewportSize()?.width ?? 0);
});

test("a_file_in_a_folder_says_which_run_and_folders_it_is_in", async ({ page }) => {
  await open(page, "more/");
  await expect(page.locator('[data-field="download"]')).toHaveCount(0);
  await page.getByRole("link", { name: "by_group/" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("by_group");
  await page.getByRole("link", { name: "heatmap.svg" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("heatmap.svg");
  await expect(page.locator('[data-field="picture"]')).toBeVisible();
  const crumbs = page.getByRole("navigation", { name: "Breadcrumbs" });
  await expect(crumbs).toHaveText(/PLOTS-1.*draw.*more.*by_group.*File/);
  await expect(page.locator('[data-field="producer"]')).toContainText("Made by step draw in run PLOTS-1");
  // An address that claims another run is not believed.
  const claimed = new URL(page.url());
  claimed.searchParams.set("run", "toy-draft-1");
  await page.goto(claimed.href);
  await expect(page.locator('[data-field="producer"]')).toContainText("Made by step draw in run PLOTS-1");
  await expect(crumbs).toHaveText(/PLOTS-1.*draw.*File/);
  await expect(crumbs).not.toContainText("TOY-DRAFT-1");
});
