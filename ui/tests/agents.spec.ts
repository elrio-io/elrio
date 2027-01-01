// Agents' keys and approving their requests on the web (ARCHITECTURE.md §19).
// On the fixture's server with logins, through the stand-in sign-in service.
import { expect, test, type Page } from "@playwright/test";
import { fixture, noBrowserErrors, signIn } from "./fixture";

/** Makes a key as the person logged in on `page`, through the API. */
async function makeKey(page: Page, agent: string): Promise<string> {
  const res = await page.request.post(`${fixture().url_logins}/api/v1/keys`, { data: { agent } });
  expect(res.status()).toBe(201);
  return ((await res.json()) as { token: string }).token;
}

/** As the agent with `key`: adds an analysis, then asks to file it in ATLAS,
 * which waits for a person. Returns the request's id. */
async function agentAsksToFile(key: string): Promise<string> {
  const base = fixture().url_logins;
  const name = `From an agent ${Date.now()}`;
  const headers = { authorization: `Bearer ${key}`, "content-type": "application/json" };
  const added = await fetch(`${base}/api/v1/analyses`, { method: "POST", headers, body: JSON.stringify({ name }) });
  expect(added.status).toBe(201);
  const { number } = (await added.json()) as { number: number };
  const asked = await fetch(`${base}/api/v1/analyses/${number}/project`, {
    method: "POST",
    headers,
    body: JSON.stringify({ project: "ATLAS" }),
  });
  expect(asked.status).toBe(202);
  return ((await asked.json()) as { request: string }).request;
}

test("a_person_makes_a_key_for_an_agent_sees_it_once_and_cancels_it", async ({ page }) => {
  await signIn(page, "/runs", "sam@example.com");
  const errors = noBrowserErrors(page);
  await page.locator("nav:visible").getByRole("link", { name: "Agents" }).click();
  await expect(page).toHaveURL(/\/agents$/);
  await expect(page.getByLabel("Agent's name")).toHaveCount(0);
  await page.getByRole("button", { name: "Connect an agent" }).click();
  await page.getByLabel("Agent's name").fill("claude-code");
  await page.getByRole("button", { name: "Make a key" }).click();
  const made = page.locator('[data-field="new-key"]');
  await expect(made).toContainText("elrio_key_");
  await expect(made).toContainText("claude mcp add elrio --env ELRIO_KEY=elrio_key_");
  const agent = page.locator('[data-key-agent="claude-code"]');
  await expect(agent).toBeVisible();
  // The form has closed, and opening it again leaves the key in sight:
  // nothing can show it a second time.
  await expect(page.getByLabel("Agent's name")).toHaveCount(0);
  await page.getByRole("button", { name: "Connect an agent" }).click();
  await expect(made).toContainText("elrio_key_");
  await page.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(made).toContainText("elrio_key_");
  // It lasts 30 days, and says when it ends.
  const ends = new Date(Date.now() + 30 * 24 * 60 * 60 * 1000).toLocaleDateString("en-GB", { day: "numeric", month: "long", year: "numeric" });
  await expect(agent.locator('[data-field="key-ends"]')).toHaveText(ends);
  // Shown once: after a reload, only its name is left.
  await page.reload();
  await expect(page.locator('[data-field="new-key"]')).toHaveCount(0);
  await expect(agent).toBeVisible();
  await expect(page.getByText("elrio_key_")).toHaveCount(0);
  await agent.getByRole("button", { name: "Cancel claude-code's key" }).click();
  await expect(page.getByRole("dialog")).toContainText("stops working at once");
  await expect(agent).toBeVisible();
  await page.getByRole("dialog").getByRole("button", { name: "Cancel the key" }).click();
  await expect(agent).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("a_waiting_request_is_approved_on_the_requests_page", async ({ page }) => {
  await signIn(page, "/runs", "priya@example.com");
  const errors = noBrowserErrors(page);
  const request = await agentAsksToFile(await makeKey(page, "claude-code"));
  await page.locator("nav:visible").getByRole("link", { name: "Requests" }).click();
  await expect(page).toHaveURL(/\/requests$/);
  const row = page.locator(`[data-request="${request}"]`);
  await expect(row).toContainText("claude-code, acting for Priya Shah");
  await expect(row).toContainText("asks to move analysis");
  await expect(row.locator('[data-field="request-state"]')).toHaveText("Waiting");
  await row.getByRole("button", { name: "Approve" }).click();
  await expect(row.locator('[data-field="request-state"]')).toHaveText("Approved by Priya Shah");
  await expect(row.getByRole("button", { name: "Approve" })).toHaveCount(0);
  expect(errors).toEqual([]);
});

test("the_link_an_agent_gives_opens_its_request_first", async ({ page }) => {
  await signIn(page, "/runs", "priya@example.com");
  const errors = noBrowserErrors(page);
  const key = await makeKey(page, "claude-code");
  const request = await agentAsksToFile(key);
  // A newer request, so that the linked one would not be first by date.
  await agentAsksToFile(key);
  await page.goto(`${fixture().url_logins}/requests?request=${request}`);
  const first = page.locator("[data-request]").first();
  await expect(first).toHaveAttribute("data-request", request);
  await expect(first).toHaveAttribute("data-chosen", "true");
  await expect(first).toBeInViewport();
  await first.getByRole("button", { name: "Approve" }).click();
  await expect(first.locator('[data-field="request-state"]')).toHaveText("Approved by Priya Shah");
  expect(errors).toEqual([]);
});

test("a_person_sees_answer_buttons_only_for_what_their_role_may_do", async ({ page, browser }) => {
  await signIn(page, "/runs", "priya@example.com");
  const request = await agentAsksToFile(await makeKey(page, "claude-code"));
  // Lee is a member, and may not file an analysis in a project.
  const lee = await browser.newPage();
  await signIn(lee, "/requests", "lee@example.com");
  const row = lee.locator(`[data-request="${request}"]`);
  await expect(row.locator('[data-field="request-state"]')).toHaveText("Waiting");
  await expect(row.getByRole("button", { name: "Approve" })).toHaveCount(0);
  await expect(row).toContainText("Only an admin may answer this");
  await lee.close();
  // Priya declines it.
  await page.goto(`${fixture().url_logins}/requests`);
  const mine = page.locator(`[data-request="${request}"]`);
  await mine.getByRole("button", { name: "Decline" }).click();
  await expect(mine.locator('[data-field="request-state"]')).toHaveText("Declined by Priya Shah");
});

test("the_menu_counts_the_requests_that_wait_for_this_person", async ({ page, browser }) => {
  test.setTimeout(60_000);
  await signIn(page, "/pipelines", "priya@example.com");
  const errors = noBrowserErrors(page);
  const count = page.locator('nav:visible [data-field="requests-waiting"]');
  await expect(page.locator('[data-field="signed-in-name"]:visible')).toBeVisible();
  const n = async () => ((await count.count()) ? parseInt(await count.innerText(), 10) : 0);
  // The menu's own first answer: other tests leave requests waiting.
  await page.waitForResponse((r) => r.url().endsWith("/api/v1/requests") && r.ok());
  await page.waitForTimeout(500);
  const before = await n();
  // It says so on whatever page is open, without a reload.
  const request = await agentAsksToFile(await makeKey(page, "claude-code"));
  await expect.poll(n, { timeout: 20_000 }).toBe(before + 1);
  await expect(count).toContainText("waiting for you");
  // Lee may not answer it, so Lee's menu has nothing.
  const lee = await browser.newPage();
  await signIn(lee, "/requests", "lee@example.com");
  await expect(lee.locator(`[data-request="${request}"]`)).toBeVisible();
  // Asked again by the menu too, which has none until it has asked.
  await lee.goto(`${fixture().url_logins}/pipelines`);
  await lee.waitForResponse((r) => r.url().endsWith("/api/v1/requests") && r.ok());
  await lee.waitForTimeout(500);
  await expect(lee.locator('[data-field="requests-waiting"]')).toHaveCount(0);
  await lee.close();
  await page.locator("nav:visible").getByRole("link", { name: "Requests" }).click();
  await page.locator(`[data-request="${request}"]`).getByRole("button", { name: "Decline" }).click();
  // At once, and not at the menu's next look.
  await expect.poll(n, { timeout: 5_000 }).toBe(before);
  expect(errors).toEqual([]);
});

test("a_new_request_does_not_move_the_buttons_of_another", async ({ page }) => {
  await signIn(page, "/runs", "priya@example.com");
  const key = await makeKey(page, "claude-code");
  const old = await agentAsksToFile(key);
  const above = [await agentAsksToFile(key), await agentAsksToFile(key)];
  await page.goto(`${fixture().url_logins}/requests`);
  const approve = page.locator(`[data-request="${old}"]`).getByRole("button", { name: "Approve" });
  await expect(approve).toBeVisible();
  // Nor do the pages' fonts.
  await page.evaluate(() => document.fonts.ready.then(() => undefined));
  const place = await approve.boundingBox();
  const first = await page.locator("[data-request]").first().getAttribute("data-request");
  const added = await agentAsksToFile(key);
  const show = page.getByRole("button", { name: /^Show \d+ new requests?$/ });
  await expect(show).toBeVisible({ timeout: 10_000 });
  await expect(page.locator("[data-request]").first()).toHaveAttribute("data-request", first ?? "");
  await expect(page.locator(`[data-request="${added}"]`)).toHaveCount(0);
  expect(await approve.boundingBox()).toEqual(place);
  // The two above it are answered somewhere else.
  for (const r of above) {
    await page.request.post(`${fixture().url_logins}/api/v1/requests/${r}/answer`, { data: { approved: false } });
    await expect(page.locator(`[data-request="${r}"] [data-field="request-state"]`)).toHaveText("Declined by Priya Shah", { timeout: 10_000 });
  }
  expect(await approve.boundingBox()).toEqual(place);
  await show.click();
  await expect(page.locator(`[data-request="${added}"]`)).toBeVisible();
  await expect(show).toBeHidden();
  for (const r of [old, added]) await page.locator(`[data-request="${r}"]`).getByRole("button", { name: "Decline" }).click();
});

test("the_menu_does_not_leave_a_page_when_the_login_ends", async ({ page }) => {
  await signIn(page, "/pipelines", "priya@example.com");
  let asked = 0;
  await page.route("**/api/v1/requests", (route) => {
    asked += 1;
    return route.fulfill({ status: 401, json: { error: "log in first" } });
  });
  const address = page.url();
  await expect.poll(() => asked, { timeout: 20_000 }).toBeGreaterThan(0);
  await page.waitForTimeout(500);
  expect(page.url()).toBe(address);
});

/** A stand-in for `elrio login` on the laptop: listens on 127.0.0.1 for the
 * browser's answer. */
async function laptop(): Promise<{ port: number; answer: Promise<URL>; close: () => void }> {
  const http = await import("node:http");
  let got: (u: URL) => void = () => {};
  const answer = new Promise<URL>((resolve) => (got = resolve));
  const server = http.createServer((req, res) => {
    res.end("ok");
    got(new URL(req.url ?? "/", "http://127.0.0.1"));
  });
  await new Promise<void>((resolve) => server.listen(0, "127.0.0.1", resolve));
  const address = server.address();
  const port = typeof address === "object" && address ? address.port : 0;
  return { port, answer, close: () => server.close() };
}

// The verifier `elrio login` would keep, and the challenge it sends for it
// (pinned in crates/engine/tests/accounts.rs).
const VERIFIER = "d".repeat(64);
const CHALLENGE = "7642afe1579e07532af8732e0c964440f728f74803528d7c40ef7c6cadbc1406";

test("a_person_allows_an_agent_on_their_laptop_and_the_laptop_collects_its_key", async ({ page }) => {
  const l = await laptop();
  // Not yet signed in: signing in comes back to the same page.
  await signIn(page, `/agents/connect?agent=claude-code&port=${l.port}&state=s1&challenge=${CHALLENGE}`, "sam@example.com");
  const errors = noBrowserErrors(page);
  const ask = page.locator('[data-field="connect-agent"]');
  await expect(ask).toContainText("claude-code");
  await expect(ask).toContainText("acts for you");
  await page.getByRole("button", { name: "Allow" }).click();
  const answer = await l.answer;
  l.close();
  expect(answer.pathname).toBe("/done");
  expect(answer.searchParams.get("state")).toBe("s1");
  const code = answer.searchParams.get("code");
  expect(code).toBeTruthy();
  // The laptop collects its key with the code and its verifier.
  const res = await fetch(`${fixture().url_logins}/api/v1/keys/collect`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ code, verifier: VERIFIER }),
  });
  expect(res.status).toBe(201);
  expect(((await res.json()) as { token: string }).token).toMatch(/^elrio_key_/);
  expect(errors).toEqual([]);
});

test("the_laptop_is_told_where_to_sign_in_when_a_load_balancer_checks_that_too", async ({ page }) => {
  const l = await laptop();
  await signIn(page, `/agents/connect?agent=claude-code&port=${l.port}&state=s4&challenge=${CHALLENGE}`, "sam@example.com");
  const front = { issuer: "https://issuer.example.com/pool", client: "command-line-client" };
  await page.route("**/api/v1/keys/hand-off", (route) => route.fulfill({ status: 201, json: { code: "c1", front } }));
  await page.getByRole("button", { name: "Allow" }).click();
  const answer = await l.answer;
  l.close();
  expect(Object.fromEntries(answer.searchParams)).toEqual({ code: "c1", state: "s4", ...front });
});

test("a_person_cancels_and_the_laptop_is_told", async ({ page }) => {
  const l = await laptop();
  await signIn(page, `/agents/connect?agent=claude-code&port=${l.port}&state=s2&challenge=${CHALLENGE}`, "sam@example.com");
  await page.getByRole("button", { name: "Cancel" }).click();
  const answer = await l.answer;
  l.close();
  expect(answer.searchParams.get("error")).toBe("cancelled");
  expect(answer.searchParams.get("state")).toBe("s2");
  expect(answer.searchParams.get("code")).toBeNull();
});

test("a_person_signs_their_command_line_in_as_themselves", async ({ page }) => {
  const l = await laptop();
  await signIn(page, `/agents/connect?as=person&port=${l.port}&state=s3&challenge=${CHALLENGE}`, "priya@example.com");
  const errors = noBrowserErrors(page);
  const ask = page.locator('[data-field="connect-agent"]');
  await expect(ask).toContainText("command line");
  await expect(ask).toContainText("as you, Priya Shah");
  await page.getByRole("button", { name: "Allow" }).click();
  const answer = await l.answer;
  // Let the browser finish going to the laptop before it goes anywhere else.
  await page.waitForURL(/127\.0\.0\.1:\d+\/done/);
  const code = answer.searchParams.get("code");
  expect(code).toBeTruthy();
  const res = await fetch(`${fixture().url_logins}/api/v1/keys/collect`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ code, verifier: VERIFIER }),
  });
  expect(res.status).toBe(201);
  // Listed on the Agents page, as the command line acting as Priya.
  await page.goto(`${fixture().url_logins}/agents`);
  const row = page.locator('[data-key-agent="command-line"]');
  await expect(row).toContainText("Your command line, signed in as you");
  // Only now: the browser may ask the laptop for an icon after its page.
  l.close();
  expect(errors).toEqual([]);
});

test("a_version_from_the_command_line_is_approved_with_one_click_by_its_person", async ({ page, browser }) => {
  await signIn(page, "/runs", "priya@example.com");
  const errors = noBrowserErrors(page);
  const base = fixture().url_logins;
  const handed = await page.request.post(`${base}/api/v1/keys/hand-off`, {
    data: { agent: "command-line", as_person: true, challenge: CHALLENGE },
  });
  expect(handed.status()).toBe(201);
  const { code } = (await handed.json()) as { code: string };
  const json = { "content-type": "application/json" };
  const collected = await fetch(`${base}/api/v1/keys/collect`, { method: "POST", headers: json, body: JSON.stringify({ code, verifier: VERIFIER }) });
  const { token } = (await collected.json()) as { token: string };
  const asked = await fetch(`${base}/api/v1/pipelines`, {
    method: "POST",
    headers: { ...json, authorization: `Bearer ${token}` },
    body: JSON.stringify({ name: "clicked", version: "1.0", source: fixture().git_source }),
  });
  expect(asked.status).toBe(202);
  const { approve_at } = (await asked.json()) as { approve_at: string };
  // Another admin or Sam cannot answer for Priya, and is told why.
  const sam = await browser.newPage();
  await signIn(sam, approve_at, "sam@example.com");
  await expect(sam.locator('[data-chosen="true"]')).toContainText("Only the person whose command line asked may approve this");
  await sam.close();
  await page.goto(`${base}${approve_at}`);
  const row = page.locator('[data-chosen="true"]');
  await expect(row).toContainText("Priya Shah's command line asks to add clicked 1.0");
  await row.getByRole("button", { name: "Approve" }).click();
  await expect(row.locator('[data-field="request-state"]')).toHaveText("Approved by Priya Shah");
  expect(errors).toEqual([]);
});
