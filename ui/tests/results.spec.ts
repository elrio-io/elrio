// What a run made and what went into it, on its page and on each file's.
import { createSocket } from "node:dgram";
import { expect, test, type Page } from "@playwright/test";
import { tableOf } from "../src/lib/table";
import { fixture, noBrowserErrors, runAt } from "./fixture";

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
  // The files between the steps are on their own tab, and can be searched.
  await page.getByRole("link", { name: "Results" }).click();
  await expect(files).toHaveCount(4);
  const between = page.locator('[data-field="files-between"]');
  await expect(between.locator("[data-result]")).toHaveCount(1);
  await expect(between.getByRole("link", { name: "model.rds", exact: true })).toBeVisible();
  await between.getByLabel("Search files").fill("DRAW");
  await expect(between).toContainText("No file matches.");
  await expect(between.locator('[data-field="files"]')).toHaveText("0 of 1 file");
  await between.getByLabel("Search files").fill("fit");
  await expect(between.locator("[data-result]")).toHaveCount(1);
  const [download] = await Promise.all([page.waitForEvent("download"), results.getByRole("link", { name: "Download volcano.png" }).click()]);
  expect(download.suggestedFilename()).toBe("volcano.png");
  expect(errors).toEqual([]);
});

test("a_runs_files_are_ordered_filtered_by_step_and_come_in_pages", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto(`/runs/${runAt("wide_ok")}?tab=results`);
  const between = page.locator('[data-field="files-between"]');
  const files = between.locator("[data-result]");
  const names = () => files.evaluateAll((rows) => rows.map((r) => r.querySelector("a")?.textContent ?? ""));
  const head = (name: string) => between.getByRole("columnheader", { name, exact: true });
  await expect(between.locator('[data-field="files"]')).toHaveText("288 files");
  await expect(files).toHaveCount(25);
  await expect(between.locator('[data-field="shown"]')).toHaveText("1 to 25 of 288");
  // In the order the steps run in, until a heading is pressed.
  await expect(head("Made by")).toHaveAttribute("aria-sort", "ascending");
  const first = await files.first().getAttribute("data-result");
  await between.getByRole("button", { name: "Next" }).click();
  await expect(between.locator('[data-field="shown"]')).toHaveText("26 to 50 of 288");
  await expect(files.first()).not.toHaveAttribute("data-result", first ?? "");
  await head("File").getByRole("button").click();
  await expect(head("File")).toHaveAttribute("aria-sort", "ascending");
  await expect(between.locator('[data-field="shown"]')).toHaveText("1 to 25 of 288");
  const sorted = await names();
  expect(sorted).toEqual([...sorted].sort(new Intl.Collator("en", { numeric: true }).compare));
  // One step's files, and how many each has.
  await between.getByRole("button", { name: /^Step/ }).click();
  const steps = between.getByRole("group", { name: "Step" }).locator("label");
  await expect(steps).toHaveCount(2);
  await expect(steps.nth(1)).toContainText("96");
  const step = (await steps.nth(1).locator("span").first().textContent()) ?? "";
  await steps.nth(1).click();
  await expect(between.locator('[data-field="files"]')).toHaveText("96 of 288 files");
  for (const made of await files.evaluateAll((rows) => rows.map((r) => r.getAttribute("data-result")))) expect(made?.startsWith(step)).toBe(true);
  // It is the same after opening a file and going back.
  await page.keyboard.press("Escape");
  await files.first().getByRole("link").first().click();
  await expect(between).toHaveCount(0);
  await page.goBack();
  await expect(between.locator('[data-field="files"]')).toHaveText("96 of 288 files");
  await expect(head("File")).toHaveAttribute("aria-sort", "ascending");
  // The end results on the same page keep their own order.
  const end = page.locator('[data-field="results"]');
  await expect(end.getByRole("columnheader", { name: "Made by" })).toHaveAttribute("aria-sort", "descending");
  await between.getByRole("button", { name: "Clear all" }).click();
  await expect(between.locator('[data-field="files"]')).toHaveText("288 files");
  expect(errors).toEqual([]);
});

test("clear_all_also_drops_a_search_of_files_still_being_typed", async ({ page }) => {
  await page.goto(`/runs/${runAt("wide_ok")}?tab=results&files-step=trim`);
  const between = page.locator('[data-field="files-between"]');
  await expect(between.locator('[data-field="files"]')).toHaveText(/^\d+ of 288 files$/);
  const search = between.getByLabel("Search files");
  await page.clock.install();
  await search.fill("liver");
  await between.getByRole("button", { name: "Clear all" }).click();
  await page.clock.runFor(1_000);
  await expect(search).toHaveValue("");
  await expect(between.locator('[data-field="files"]')).toHaveText("288 files");
});

test("the_next_page_starts_at_its_top", async ({ page }) => {
  const between = page.locator('[data-field="files-between"]');
  const files = between.locator("[data-result]");
  for (const [width, height] of [[1280, 700], [390, 844]] as const) {
    await page.setViewportSize({ width, height });
    await page.goto(`/runs/${runAt("wide_ok")}?tab=results`);
    await expect(files).toHaveCount(25);
    await files.last().scrollIntoViewIfNeeded();
    await between.getByRole("button", { name: "Next" }).click();
    await expect(between.locator('[data-field="shown"]')).toHaveText("26 to 50 of 288");
    // Its first file is in sight, and nothing lies over it.
    const link = files.first().getByRole("link").first();
    await expect
      .poll(() =>
        link.evaluate((a) => {
          const { left, top, height } = a.getBoundingClientRect();
          return a.contains(document.elementFromPoint(left + 5, top + height / 2));
        }),
      )
      .toBe(true);
  }
});

test("files_are_ordered_by_size_with_folders_last", async ({ page }) => {
  await page.goto("/runs/plots-1");
  const results = page.locator('[data-field="results"]');
  const sizes = () => results.locator("[data-result]").evaluateAll((rows) => rows.map((r) => (r.querySelector("td:nth-child(3)")?.lastElementChild?.textContent ?? "").trim()));
  const bytes = (s: string) => Number.parseFloat(s) * (s.endsWith("KiB") ? 1024 : 1);
  const size = results.getByRole("columnheader", { name: "Size" });
  for (const way of ["descending", "ascending"]) {
    await size.getByRole("button").click();
    await expect(size).toHaveAttribute("aria-sort", way);
    const all = await sizes();
    expect(all.at(-1)).toBe("folder");
    const files = all.slice(0, -1).map(bytes);
    expect(new Set(files).size).toBeGreaterThan(1);
    expect(files).toEqual([...files].sort((a, b) => (way === "ascending" ? a - b : b - a)));
  }
});

test("a_run_that_failed_lists_no_end_results", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.failed}`);
  await expect(page.locator("[data-step]").first()).toBeVisible();
  await expect(page.locator('[data-field="results"]')).toHaveCount(0);
  await page.getByRole("link", { name: "Results" }).click();
  await expect(page.getByText("This run has no end results, because it did not succeed.")).toBeVisible();
  // What its finished steps made is there all the same.
  await expect(page.locator('[data-field="files-between"] [data-result]')).toHaveCount(2);
  await expect(page.locator('[data-field="results"]')).toHaveCount(0);
});

test("a_runs_page_says_what_went_into_it", async ({ page }) => {
  await page.goto("/runs/plots-1?tab=inputs");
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
  await page.goto("/runs/plots-1?tab=inputs");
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
  // A call between browsers, WebRTC, is no request: it shows only here.
  const calls = createSocket("udp4");
  let called = 0;
  calls.on("message", () => called++);
  const port = await new Promise<number>((done) => calls.bind(0, "127.0.0.1", () => done(calls.address().port)));
  await page.goto("/");
  await page.evaluate(() => localStorage.setItem("secret", "elrio's own"));
  await open(page, "report.html");
  const report = page.frameLocator('[data-field="report"]');
  await expect(report.locator("#chart")).toHaveText("chart drawn by code");
  await expect(report.locator("#done")).toBeVisible();
  for (const what of ["page", "elrio", "elsewhere", "picture", "window", "top"]) {
    await expect(report.locator(`#${what}`)).toHaveText("refused");
  }
  // The storage and cookies it finds are stand-ins, with only what it put
  // there itself.
  await expect(report.locator("#cookie")).toHaveText("[]");
  await expect(report.locator("#storage")).toHaveText("1 null");
  expect(sent).toEqual([]);
  // The page around it stands, and the report can't leave for a website
  // with what it holds in the address.
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("report.html");
  const frame = page.frames().find((f) => f !== page.mainFrame());
  await frame?.evaluate((to) => {
    const call = `const p = new RTCPeerConnection({ iceServers: [{ urls: "stun:127.0.0.1:${to}" }] });
      p.createDataChannel("a"); p.createOffer().then((o) => p.setLocalDescription(o));`;
    (0, eval)(`{${call}}`);
    // A frame of its own would undo anything that the page took away.
    const inner = document.createElement("iframe");
    inner.srcdoc = `<script>${call}</scr` + "ipt>";
    document.body.append(inner);
  }, port);
  await page.waitForTimeout(1_500);
  expect(called, "WebRTC").toBe(0);
  calls.close();
  await frame?.evaluate(() => {
    location.href = "https://example.com/?results=secret";
  });
  await page.waitForTimeout(500);
  expect(sent).toEqual([]);
});

test("a_report_is_not_opened_as_a_page_of_elrios_own_address", async ({ page }) => {
  await open(page, "report.html");
  const src = (await page.locator('[data-field="report"]').getAttribute("src")) ?? "";
  // Also not from the copy that the browser kept for the frame.
  const answer = await page.goto(src);
  expect(answer?.status()).toBe(400);
  await expect(page.locator("body")).toContainText("only inside its own page");
});

test("a_file_that_does_not_fit_a_table_is_not_shown_as_one", () => {
  const rows = (name: string, text: string, cut = false) => tableOf(name, text, cut, 1_000)?.rows;
  const table = [["gene", "lfc", "padj"], ["Pla1", "2,5", "0,001"]];
  // Excel and R save this where the decimal sign is a comma.
  expect(rows("a.csv", "gene;lfc;padj\nPla1;2,5;0,001\n")).toEqual(table);
  expect(rows("a.csv", 'gene,lfc,padj\r\nPla1,"2,5","0,001"\r\n')).toEqual(table);
  // R leaves out the first heading.
  expect(rows("a.tsv", "lfc\tpadj\nPla1\t2.5\t0.001\n")).toEqual([["", "lfc", "padj"], ["Pla1", "2.5", "0.001"]]);
  // One cell more in each row: a comma at its end, or a decimal one.
  expect(rows("a.csv", "gene,lfc\nPla1,1,\nPla2,2,\n")).toBeUndefined();
  expect(rows("a.csv", "gene,lfc\nPla1,1,5\nPla2,2,5\n")).toBeUndefined();
  // One row too long, a quote that never ends, and one that ends too soon.
  expect(rows("a.csv", "gene,lfc\nPla1,2.5\nPla3,3.1,note\n")).toBeUndefined();
  expect(rows("a.csv", 'gene,lfc\nPla1,2.5\n"5 prime end,3.1\nPla3,1\n')).toBeUndefined();
  expect(rows("a.csv", 'gene,lfc\nPla1,"5" end"\n')).toBeUndefined();
  expect(rows("a.txt", "no table\nat all\n")).toBeUndefined();
  // The start of a long file ends in half a line.
  expect(rows("a.csv", "gene,lfc\nPla1,2.5\nPl", true)).toEqual([["gene", "lfc"], ["Pla1", "2.5"]]);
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
