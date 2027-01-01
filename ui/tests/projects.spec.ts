// Projects and run numbers (ARCHITECTURE.md §18): each run's number
// from its pipeline, title and optional project in the list, a page per project, and run pages at the
// run's number.
import { expect, test } from "@playwright/test";
import { editDetails, fixture, noBrowserErrors, runMenu, signIn, startRun } from "./fixture";

const row = (run: string) => `[data-run="${run}"]`;

test("the_runs_list_shows_each_runs_number_title_and_project", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/");
  const atlas = page.locator(row(fixture().runs.fanout));
  await expect(atlas.locator('[data-field="number"]')).toHaveText("FANOUT-DRAFT-1");
  await expect(atlas.locator('[data-field="title"]')).toHaveText("Batch 3");
  await expect(atlas.locator('[data-field="project"]')).toHaveText("Tumour atlas");
  await expect(page.locator(`${row(fixture().runs.ok)} [data-field="number"]`)).toHaveText(/^TOY-DRAFT-\d+$/);
  // A run in no project says so.
  await expect(page.locator(`${row(fixture().runs.ok)} [data-field="project"]`)).toHaveText("–");
  // The row leads to the run's page, at its number.
  await atlas.locator('[data-field="number"]').click();
  await expect(page).toHaveURL(/\/runs\/fanout-draft-1$/);
  expect(errors).toEqual([]);
});

test("the_projects_page_lists_each_project_with_its_runs", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/");
  await page.getByRole("link", { name: "Projects" }).click();
  await expect(page).toHaveURL(/\/projects$/);
  const atlas = page.locator('[data-project="ATLAS"]');
  await expect(atlas).toContainText("Tumour atlas");
  // The launch form's test may file more runs here meanwhile.
  await expect(atlas.locator('[data-field="runs"]')).toHaveText(/^\d+$/);
  await expect(atlas.locator('[data-field="last-run"]')).toHaveText(/^\d+ \w+ \d{4}, /);
  await expect(atlas.locator('[data-field="analyses"]')).toHaveText(/^\d+$/);
  // There is no Default project.
  await expect(page.locator('[data-project="RUN"]')).toHaveCount(0);
  await atlas.getByRole("link", { name: "Tumour atlas" }).click();
  await expect(page).toHaveURL(/\/projects\/atlas$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Tumour atlas");
  // Only its own runs.
  await expect(page.locator(row(fixture().runs.fanout))).toBeVisible();
  await expect(page.locator(row(fixture().runs.ok))).toHaveCount(0);
  const numbers = await page.locator('[data-run] [data-field="number"]').allInnerTexts();
  // Numbers come from the pipeline, not the project.
  expect(numbers).toContain("FANOUT-DRAFT-1");
  expect(errors).toEqual([]);
});

test("a_run_page_is_at_its_number", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/runs/fanout-draft-1");
  await expect(page.getByRole("heading", { level: 1 })).toContainText("FANOUT-DRAFT-1");
  await expect(page.locator('[data-field="run-title"]')).toHaveText("Batch 3");
  await expect(page.locator('[data-field="run-project"]')).toHaveText("Tumour atlas");
  expect(errors).toEqual([]);
});

test("a_link_with_the_long_code_opens_the_same_page", async ({ page }) => {
  await page.goto(`/runs/${fixture().runs.fanout}`);
  await expect(page).toHaveURL(/\/runs\/fanout-draft-1$/);
  await expect(page.getByRole("heading", { level: 1 })).toContainText("FANOUT-DRAFT-1");
});

test("an_address_in_capitals_moves_to_lowercase", async ({ page }) => {
  await page.goto("/runs/FANOUT-DRAFT-1");
  await expect(page).toHaveURL(/\/runs\/fanout-draft-1$/);
  await expect(page.getByRole("heading", { level: 1 })).toContainText("FANOUT-DRAFT-1");
  await page.goto("/projects/ATLAS");
  await expect(page).toHaveURL(/\/projects\/atlas$/);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Tumour atlas");
});

test("a_project_is_added_on_the_projects_page", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/projects");
  // What is there already comes first; the form opens when it is asked for.
  await expect(page.locator('[data-project="ATLAS"]')).toBeVisible();
  await expect(page.getByLabel("Name")).toHaveCount(0);
  const add = page.getByRole("button", { name: "Add a project" });
  await add.click();
  await expect(page.getByLabel("Name")).toBeFocused();
  // Changing one's mind closes it, and the keyboard is where it was.
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByLabel("Name")).toHaveCount(0);
  await expect(add).toBeFocused();
  await add.click();
  await page.getByLabel("Name").fill("Proteomics pilot");
  await page.getByLabel("Key").fill("PROT");
  await page.getByRole("button", { name: "Add the project" }).click();
  const added = page.locator('[data-project="PROT"]');
  await expect(added).toContainText("Proteomics pilot");
  await expect(added.locator('[data-field="runs"]')).toHaveText("0");
  await expect(added.locator('[data-field="last-run"]')).toHaveText("Never");
  // What is in no project comes last.
  await expect(page.locator("[data-project]").last()).toHaveAttribute("data-project", "-");
  await expect(page.getByLabel("Name")).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("a_runs_title_is_changed_from_its_page", async ({ page }) => {
  test.setTimeout(90_000);
  const errors = noBrowserErrors(page);
  const { run, done } = await startRun("ok");
  await done;
  await page.goto(`/runs/${run}`);
  await expect(page).toHaveURL(/\/runs\/[a-z][a-z0-9]*-(draft-)?\d+$/);
  await editDetails(page);
  await page.getByLabel("Title").fill("Checked by hand");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  // It is the heading, with the pipeline's name below it.
  await expect(page.getByRole("heading", { level: 1 })).toHaveText(/^TOY-DRAFT-\d+ · Checked by hand$/);
  await expect(page.locator('[data-field="run-pipeline"]')).toHaveText("toy draft");
  await expect(page.locator('[data-field="edit-details"]')).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("a_run_is_filed_in_a_project_from_its_page", async ({ page }) => {
  test.setTimeout(90_000);
  const errors = noBrowserErrors(page);
  const { run, done } = await startRun("ok");
  await done;
  await page.goto(`/runs/${run}`);
  await expect(page).toHaveURL(/\/runs\/[a-z][a-z0-9]*-(draft-)?\d+$/);
  const address = page.url();
  await expect(page.locator('[data-field="run-project"]')).toHaveCount(0);
  await editDetails(page);
  await page.getByLabel("Project").selectOption("ATLAS");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.locator('[data-field="run-project"]')).toHaveText("Tumour atlas");
  // Its number, and so its address, stay the same.
  expect(page.url()).toBe(address);
  // Taken out again, so the other tests see ATLAS as the fixture left it.
  await editDetails(page);
  await page.getByLabel("Project").selectOption("");
  await page.getByRole("button", { name: "Save", exact: true }).click();
  await expect(page.locator('[data-field="run-project"]')).toHaveCount(0);
  expect(page.url()).toBe(address);
  expect(errors).toEqual([]);
});

test("nothing_can_be_added_or_changed_without_allow_launch", async ({ page }) => {
  const f = fixture();
  await page.goto(`${f.url_no_launch}/projects`);
  await expect(page.getByText("on the command line")).toBeVisible();
  await expect(page.getByRole("button", { name: "Add a project" })).toHaveCount(0);
  await page.goto(`${f.url_no_launch}/runs/fanout-draft-1`);
  await expect(page.locator('[data-field="run-title"]')).toHaveText("Batch 3");
  await runMenu(page);
  await expect(page.getByRole("button", { name: "Edit details" })).toHaveCount(0);
});

test("an_admin_adds_members_on_a_projects_page_and_only_members_see_it", async ({ page, browser }) => {
  // On the server with logins, with a project of its own, so that the
  // other tests see ATLAS as the fixture left it.
  const f = fixture();
  const signIn = async (p: typeof page, path: string, email: string) => {
    await p.goto(`${f.url_logins}${path}`);
    await p.getByLabel("Email", { exact: true }).fill(email);
    await p.getByRole("button", { name: "Sign in" }).click();
  };
  await signIn(page, "/projects", "priya@example.com");
  const errors = noBrowserErrors(page);
  const key = `M${String(Date.now()).slice(-8)}`;
  const made = await page.request.post(`${f.url_logins}/api/v1/projects`, { data: { name: "Client X", key } });
  expect(made.status()).toBe(201);
  await page.goto(`${f.url_logins}/projects/${key.toLowerCase()}?tab=members`);
  const members = page.locator('[data-field="members"]');
  await expect(members).toContainText("Priya Shah");
  await page.getByRole("button", { name: "Add a member" }).click();
  await page.getByLabel("Member", { exact: true }).selectOption({ label: "Lee Park (lee@example.com)" });
  await page.getByRole("button", { name: "Add", exact: true }).click();
  await expect(members.locator("[data-member]").filter({ hasText: "Lee Park" })).toHaveCount(1);
  // Lee now sees the project; removed, Lee no longer does.
  const lee = await browser.newPage();
  await signIn(lee, "/projects", "lee@example.com");
  await expect(lee.locator(`[data-project="${key}"]`)).toBeVisible();
  await members.getByRole("button", { name: "Remove Lee Park" }).click();
  await expect(page.getByRole("dialog")).toContainText("no longer sees");
  await expect(members.locator("[data-member]").filter({ hasText: "Lee Park" })).toHaveCount(1);
  await page.getByRole("dialog").getByRole("button", { name: "Remove from the project" }).click();
  await expect(members.locator("[data-member]").filter({ hasText: "Lee Park" })).toHaveCount(0);
  await lee.reload();
  await expect(lee.getByRole("heading", { level: 1 })).toHaveText("Projects");
  await expect(lee.locator(`[data-project="${key}"]`)).toHaveCount(0);
  await lee.close();
  expect(errors).toEqual([]);
});

test("an_admin_lists_a_projects_s3_folders_and_a_member_sees_them", async ({ page, browser }) => {
  const f = fixture();
  await page.goto(`${f.url_logins}/projects`);
  await page.getByLabel("Email", { exact: true }).fill("priya@example.com");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Projects");
  const errors = noBrowserErrors(page);
  const key = `F${String(Date.now()).slice(-8)}`;
  const made = await page.request.post(`${f.url_logins}/api/v1/projects`, { data: { name: "Client Y", key } });
  expect(made.status()).toBe(201);
  const member = await page.request.post(`${f.url_logins}/api/v1/projects/${key}/members`, { data: { account: "sam@example.com" } });
  expect(member.status()).toBe(200);
  await page.goto(`${f.url_logins}/projects/${key.toLowerCase()}?tab=members`);
  const folders = page.locator('[data-field="project-folders"]');
  await expect(folders).toContainText("No folders yet");
  const folder = `s3://lab-data/${key.toLowerCase()}/`;
  await page.getByRole("button", { name: "Add a folder" }).click();
  await page.getByLabel("Folder", { exact: true }).fill(folder);
  await page.getByRole("button", { name: "Add the folder" }).click();
  await expect(folders.locator("[data-folder]").filter({ hasText: folder })).toHaveCount(1);
  // Sam, a member, sees it and cannot change it.
  const sam = await browser.newPage();
  await sam.goto(`${f.url_logins}/projects/${key.toLowerCase()}?tab=members`);
  await sam.getByLabel("Email", { exact: true }).fill("sam@example.com");
  await sam.getByRole("button", { name: "Sign in" }).click();
  await expect(sam.locator('[data-field="project-folders"]')).toContainText(folder);
  await expect(sam.getByRole("button", { name: "Add a folder" })).toHaveCount(0);
  await sam.close();
  await folders.getByRole("button", { name: `Remove ${folder}` }).click();
  await expect(page.getByRole("dialog")).toContainText("anyone who may start runs");
  await expect(folders).toContainText(folder);
  await page.getByRole("dialog").getByRole("button", { name: "Remove the folder" }).click();
  await expect(folders).toContainText("No folders yet");
  expect(errors).toEqual([]);
});

test("an_admin_connects_a_bucket_and_a_member_starts_a_run_on_its_files", async ({ page, browser }) => {
  test.setTimeout(90_000);
  const f = fixture();
  await signIn(page, "/projects", "priya@example.com");
  const errors = noBrowserErrors(page);
  const key = `B${String(Date.now()).slice(-8)}`;
  const made = await page.request.post(`${f.url_logins}/api/v1/projects`, { data: { name: "Client Z", key } });
  expect(made.status()).toBe(201);
  const member = await page.request.post(`${f.url_logins}/api/v1/projects/${key}/members`, { data: { account: "sam@example.com" } });
  expect(member.status()).toBe(200);
  await page.goto(`${f.url_logins}/projects/${key.toLowerCase()}?tab=members`);
  const buckets = page.locator('[data-field="project-buckets"]');
  await expect(buckets).toContainText("No bucket is connected to this project.");
  await page.getByRole("button", { name: "Connect a bucket" }).click();
  await expect(page.getByLabel("Bucket", { exact: true })).toHaveValue("elrio-test-team");
  await page.getByLabel("Folder in it").fill(f.team_s3.replace("s3://elrio-test-team/", ""));
  await page.getByRole("button", { name: "Connect it" }).click();
  await expect(buckets.locator(`[data-place="${f.team_s3}"]`)).toContainText("This project");

  // Sam sees it, can't change it, and browses from it without an address.
  const sam = await browser.newPage();
  await signIn(sam, `/projects/${key.toLowerCase()}?tab=members`, "sam@example.com");
  await expect(sam.locator('[data-field="project-buckets"]')).toContainText(f.team_s3);
  await expect(sam.getByRole("button", { name: "Connect a bucket" })).toHaveCount(0);
  await expect(sam.getByRole("button", { name: `Disconnect ${f.team_s3}` })).toHaveCount(0);
  await sam.goto(`${f.url_logins}/pipelines/fanout/1.0/start`);
  const sheet = sam.locator('[data-option="samplesheet"]');
  await sheet.getByRole("radio", { name: "Use a CSV file" }).check();
  await sheet.getByRole("button", { name: "Browse" }).click();
  await sheet.getByRole("list", { name: "Buckets" }).getByRole("button", { name: f.team_s3 }).click();
  const files = sheet.getByRole("list", { name: "Files" });
  await expect(files).toContainText("good/");
  // Nothing above the connected folder is open, so the way back is the list.
  await expect(files.getByRole("button", { name: "↑ up" })).toHaveCount(0);
  await sheet.getByRole("button", { name: "All your buckets" }).click();
  await sheet.getByRole("list", { name: "Buckets" }).getByRole("button", { name: f.team_s3 }).click();
  await files.getByRole("button", { name: "good/" }).click();
  await files.getByRole("button", { name: /^samples\.csv/ }).click();
  await expect(sheet.getByRole("textbox")).toHaveValue(`${f.team_s3}good/samples.csv`);
  const on = sam.locator('[data-field="wizard-buttons"]');
  await on.getByRole("button", { name: /^Next/ }).click();
  await on.getByRole("button", { name: /^Check/ }).click();
  await on.getByRole("button", { name: /^Next/ }).click();
  // Only the connected project can have the run.
  const project = sam.getByLabel("Project", { exact: true });
  await expect(project).toHaveValue(key);
  await expect(project.getByRole("option")).toHaveCount(1);
  await sam.getByRole("button", { name: "Start the run" }).click();
  await expect(sam).toHaveURL(/\/runs\//);
  await expect(sam.getByText("succeeded").first()).toBeVisible({ timeout: 45_000 });
  await sam.close();

  await buckets.getByRole("button", { name: `Disconnect ${f.team_s3}` }).click();
  await expect(page.getByRole("dialog")).toContainText("Runs that have started go on");
  await page.getByRole("dialog").getByRole("button", { name: "Disconnect it" }).click();
  await expect(buckets).toContainText("No bucket is connected to this project.");
  expect(errors).toEqual([]);
});

test("only_an_admin_sees_how_to_change_members", async ({ page }) => {
  const f = fixture();
  await page.goto(`${f.url_logins}/projects/atlas?tab=members`);
  await page.getByLabel("Email", { exact: true }).fill("sam@example.com");
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.locator('[data-field="members"]')).toContainText("Sam Okafor");
  await expect(page.getByRole("button", { name: "Add a member" })).toHaveCount(0);
});

test("the_list_of_projects_says_how_many_runs_are_going", async ({ page }) => {
  test.setTimeout(90_000);
  const { done, release } = await startRun("held");
  await page.goto("/projects");
  const going = page.locator('[data-project="-"] [data-field="running"]');
  await expect(going).toHaveText(/^[1-9]\d*$/);
  release();
  await done;
});

test("runs_in_no_project_have_a_page_of_their_own", async ({ page }) => {
  await page.goto("/projects");
  const none = page.locator('[data-project="-"]');
  await expect(none).toContainText("No project");
  await expect(none.locator('[data-field="runs"]')).toHaveText(/^[1-9]\d*$/);
  await none.getByRole("link", { name: "No project" }).click();
  await expect(page).toHaveURL(/\/projects\/-$/);
  await expect(page.locator(row(fixture().runs.ok))).toBeVisible();
  await expect(page.locator(row(fixture().runs.fanout))).toHaveCount(0);
  // Without logins nobody is a member, so there is no such tab.
  await expect(page.getByRole("navigation", { name: "Parts of this project" }).getByRole("link")).toHaveText(["Runs", "Analyses"]);
});

test("a_server_that_only_reads_says_how_to_add_an_analysis", async ({ page }) => {
  await page.goto(`${fixture().url_no_launch}/projects/atlas?tab=analyses`);
  await expect(page.locator("main")).toContainText("with elrio analyses on the command line");
  await expect(page.getByRole("button", { name: "Add an analysis" })).toHaveCount(0);
});

test("a_project_is_set_to_clean_up_its_runs_by_themselves", async ({ page }) => {
  const errors = noBrowserErrors(page);
  await page.goto("/projects/atlas");
  await page.getByRole("link", { name: "Storage" }).click();
  const now = page.locator('[data-field="cleanup-now"]');
  await expect(now).toContainText("only by hand");
  const itself = page.getByLabel("Clean up this project's runs by themselves");
  await itself.check();
  await page.getByLabel("Days after a run succeeds").fill("45");
  await page.getByRole("button", { name: "Save" }).click();
  await expect(now).toContainText("45 days after they succeed");
  await page.reload();
  await expect(page.getByLabel("Days after a run succeeds")).toHaveValue("45");
  await itself.uncheck();
  await page.getByRole("button", { name: "Save" }).click();
  await expect(now).toContainText("only by hand");
  expect(errors).toEqual([]);
});
