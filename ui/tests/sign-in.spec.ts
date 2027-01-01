// Logins and roles on the pages (ARCHITECTURE.md §19), on the
// fixture's server with logins, through the stand-in sign-in service.
import { expect, test, type Page } from "@playwright/test";
import { fixture, noBrowserErrors, runMenu } from "./fixture";

/** Opens `path` on the server with logins and signs in as `email` at the
 * stand-in service. */
async function signIn(page: Page, path: string, email: string) {
  await page.goto(`${fixture().url_logins}${path}`);
  await expect(page.getByRole("heading", { name: "Stand-in sign-in" })).toBeVisible();
  await page.getByLabel("Email", { exact: true }).fill(email);
  await page.getByRole("button", { name: "Sign in" }).click();
}

test("signing_in_names_the_person_and_signing_out_ends_it", async ({ page }) => {
  await signIn(page, "/analyses", "sam@example.com");
  // Back on the page asked for.
  await expect(page).toHaveURL(new RegExp(`${fixture().url_logins}/analyses$`));
  const errors = noBrowserErrors(page);
  const who = page.locator('nav:visible [data-field="signed-in"]');
  await expect(who.locator('[data-field="signed-in-name"]')).toHaveText("Sam Okafor");
  await expect(who).toContainText("Role: launch");
  await expect(page.locator('[data-analysis="1"]')).toBeVisible();
  expect(errors).toEqual([]);
  // Once signed out, the browser logs the server's 401s, which are expected.
  await who.getByRole("button", { name: "Sign out" }).click();
  await expect(page.getByRole("heading", { name: "Stand-in sign-in" })).toBeVisible();
  // Signed out: the pages ask to sign in again.
  await page.goto(`${fixture().url_logins}/analyses`);
  await expect(page.getByRole("heading", { name: "Stand-in sign-in" })).toBeVisible();
});

test("a_sign_in_that_ended_at_the_load_balancer_is_made_again", async ({ page }) => {
  await signIn(page, "/analyses", "sam@example.com");
  await expect(page.locator('[data-analysis="1"]')).toBeVisible();
  // AWS's load balancer answers so once its own sign-in has ended.
  await page.route("**/api/v1/**", (route) => route.fulfill({ status: 302, headers: { location: "https://issuer.example.com/authorize" } }));
  await page.goto(`${fixture().url_logins}/analyses`);
  await expect(page.getByRole("heading", { name: "Stand-in sign-in" })).toBeVisible();
});

test("a_member_sees_no_buttons_that_change_anything", async ({ page }) => {
  await signIn(page, "/analyses", "lee@example.com");
  await expect(page.locator('[data-analysis="1"]')).toBeVisible();
  await expect(page.getByRole("button", { name: "Add an analysis" })).toHaveCount(0);
  await page.goto(`${fixture().url_logins}/analyses/1`);
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Batch 3 quantification");
  await expect(page.getByRole("button", { name: "Rename" })).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Change the project" })).toHaveCount(0);
  await page.goto(`${fixture().url_logins}/runs/fanout-draft-1`);
  await expect(page.locator('[data-field="run-analysis"]')).toHaveText("Batch 3 quantification");
  await runMenu(page);
  await expect(page.getByRole("button", { name: "Edit details" })).toHaveCount(0);
});

test("launch_organises_analyses_but_an_admin_moves_them_between_projects", async ({ page }) => {
  await signIn(page, "/analyses/1", "sam@example.com");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Batch 3 quantification");
  await expect(page.getByRole("button", { name: "Rename" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Change the project" })).toHaveCount(0);
  await page.context().clearCookies();
  await signIn(page, "/analyses/1", "priya@example.com");
  await expect(page.getByRole("heading", { level: 1 })).toHaveText("Batch 3 quantification");
  await expect(page.getByRole("button", { name: "Change the project" })).toBeVisible();
  await expect(page.locator('nav:visible [data-field="signed-in"]')).toContainText("Admin");
});

test("someone_not_on_the_list_is_told_to_ask_an_admin", async ({ page }) => {
  await signIn(page, "/", "stranger@example.com");
  await expect(page.locator('[data-field="sign-in-problem"]')).toContainText("Ask an admin to add you");
});
