// The Accounts page (ARCHITECTURE.md §19): an admin adds an account,
// changes its role and removes it; nobody else sees those controls.
// On the fixture's server with logins, through the stand-in sign-in service.
import { expect, test, type Page } from "@playwright/test";
import { fixture, noBrowserErrors } from "./fixture";

async function signIn(page: Page, path: string, email: string) {
  await page.goto(`${fixture().url_logins}${path}`);
  await page.getByLabel("Email", { exact: true }).fill(email);
  await page.getByRole("button", { name: "Sign in" }).click();
}

test("an_admin_adds_an_account_changes_its_role_and_removes_it", async ({ page }) => {
  await signIn(page, "/runs", "priya@example.com");
  const errors = noBrowserErrors(page);
  await page.locator("nav:visible").getByRole("link", { name: "Accounts" }).click();
  await expect(page).toHaveURL(/\/accounts$/);
  await expect(page.locator('[data-account="sam@example.com"]')).toContainText("Sam Okafor");
  await page.getByLabel("Name").fill("Kim Lee");
  await page.getByLabel("Email").fill("kim@example.com");
  await page.getByLabel("Role", { exact: true }).selectOption("launch");
  await page.getByRole("button", { name: "Add the account" }).click();
  await expect(page.locator('[data-field="account-added"]')).toHaveText("Added Kim Lee. They can now log in with kim@example.com.");
  const kim = page.locator('[data-account="kim@example.com"]');
  await expect(kim.getByLabel("Role of Kim Lee")).toHaveValue("launch");
  // Changing what someone may do asks first, and changing one's mind changes nothing.
  await kim.getByLabel("Role of Kim Lee").selectOption("admin");
  await expect(page.getByRole("dialog")).toContainText("Make Kim Lee an admin?");
  await page.getByRole("dialog").getByRole("button", { name: "Keep it as it is" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(kim.getByLabel("Role of Kim Lee")).toHaveValue("launch");
  await kim.getByLabel("Role of Kim Lee").selectOption("member");
  await page.getByRole("dialog").getByRole("button", { name: "Change the role" }).click();
  await expect(kim.getByLabel("Role of Kim Lee")).toHaveValue("member");
  await page.reload();
  await expect(kim.getByLabel("Role of Kim Lee")).toHaveValue("member");
  await kim.getByRole("button", { name: "Remove Kim Lee" }).click();
  await expect(page.getByRole("dialog")).toContainText("can no longer log in");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
  await expect(kim).not.toContainText("Removed");
  await kim.getByRole("button", { name: "Remove Kim Lee" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Remove the account" }).click();
  await expect(kim).toContainText("Removed");
  expect(errors).toEqual([]);
});

test("a_removal_that_fails_says_so_whatever_was_pressed_meanwhile", async ({ page }) => {
  await signIn(page, "/accounts", "priya@example.com");
  let fail = () => {};
  const held = new Promise<void>((resolve) => (fail = resolve));
  await page.route("**/api/v1/accounts/*/remove", async (route) => {
    await held;
    await route.fulfill({ status: 500, json: { error: "the database is away" } });
  });
  await page.getByRole("button", { name: "Remove Lee Park" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Remove the account" }).click();
  // The browser lets a page refuse only the first of these.
  await page.keyboard.press("Escape");
  await page.keyboard.press("Escape");
  fail();
  await expect(page.getByRole("dialog")).toContainText("the database is away");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("dialog")).toHaveCount(0);
});

test("an_admin_sends_an_invite_again_where_the_server_sends_invites", async ({ page }) => {
  await signIn(page, "/runs", "priya@example.com");
  const errors = noBrowserErrors(page);
  // The fixture has no Cognito: without it there is no invite to send.
  await page.goto(`${fixture().url_logins}/accounts`);
  const sam = page.locator('[data-account="sam@example.com"]');
  await expect(sam.getByLabel("Role of Sam Okafor")).toBeVisible();
  await expect(sam.getByRole("button", { name: "Send Sam Okafor's invite again" })).toHaveCount(0);
  // As a server with Cognito answers (crates/cli/tests/sign_in.rs covers
  // the server itself).
  await page.route("**/api/v1/permissions", async (route) => {
    const res = await route.fetch();
    await route.fulfill({ response: res, json: { ...(await res.json()), invites: true } });
  });
  let sent = "";
  await page.route("**/api/v1/accounts/*/invite", async (route) => {
    sent = route.request().url();
    await route.fulfill({ json: { number: 2, email: "sam@example.com", name: "Sam Okafor", role: "launch" } });
  });
  await page.reload();
  await sam.getByRole("button", { name: "Send Sam Okafor's invite again" }).click();
  await expect(sam.locator('[data-field="invite-sent"]')).toHaveText("Sent, with a new first password that lasts 7 days.");
  expect(sent).toMatch(/\/api\/v1\/accounts\/\d+\/invite$/);
  expect(errors).toEqual([]);
});

test("only_an_admin_sees_how_to_change_accounts", async ({ page }) => {
  await signIn(page, "/accounts", "sam@example.com");
  await expect(page.locator('[data-account="priya@example.com"]')).toContainText("admin");
  await expect(page.getByRole("button", { name: "Add the account" })).toHaveCount(0);
  await expect(page.getByLabel("Role of Priya Shah")).toHaveCount(0);
  await expect(page.getByText("Only an admin adds accounts")).toBeVisible();
});

test("an_admin_lets_in_the_company_directory_and_closes_it_again", async ({ page }) => {
  // A domain no other test signs in with, so they are not affected.
  await signIn(page, "/accounts", "priya@example.com");
  const errors = noBrowserErrors(page);
  const directory = page.locator('[data-field="directory"]');
  await expect(directory).toContainText("Only people added here may log in.");
  await page.getByLabel("Company domain").fill("directory.test");
  await page.getByRole("button", { name: "Let in anyone at this domain" }).click();
  await expect(directory).toContainText("Anyone the sign-in service vouches for at directory.test may log in, and joins as a member.");
  await page.reload();
  await expect(directory).toContainText("at directory.test may log in");
  await page.getByRole("button", { name: "Stop letting in new people" }).click();
  await expect(directory).toContainText("Only people added here may log in.");
  expect(errors).toEqual([]);
});

test("only_an_admin_sees_the_directory_switch", async ({ page }) => {
  await signIn(page, "/accounts", "sam@example.com");
  await expect(page.locator('[data-field="directory"]')).toBeVisible();
  await expect(page.getByLabel("Company domain")).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Stop letting in new people" })).toHaveCount(0);
});
