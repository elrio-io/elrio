// Helpers shared by the browser tests: the fixture's server, and starting
// a run of one of its pipelines while a test watches.
import { type ChildProcess, spawn } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { expect, type Page, test } from "@playwright/test";

export interface Fixture {
  url: string;
  /** The same store and database, served without --allow-launch. */
  url_no_launch: string;
  /** The same runs on a server with logins, through the stand-in sign-in
   * service, as Priya Shah (admin), Sam Okafor (launch) or Lee Park
   * (member), each at example.com. */
  url_logins: string;
  /** In LocalStack: `good/` (the fan-out batch) and `bad/` (a missing
   * file and an empty prefix), ending in `/`. */
  s3: string;
  /** The same in the team's own bucket, which the server with logins keeps
   * closed until an admin connects it. */
  team_s3: string;
  /** A git source the server with logins may add, as `greeting` 1.0: the
   * `gated` pipeline, tagged `greeting-v1` in a local repository. */
  git_source: string;
  db: string;
  store: string;
  elrio: string;
  path: string;
  /** `slow` runs for 20 s. `held` runs until its test opens the gate, and so
   * does `parts`, which then runs `each` for the table that `list` makes. */
  pipelines: Record<"big" | "failed" | "fanout" | "held" | "ok" | "parts" | "slow", string>;
  /** Where the gates of `held` and `parts` runs go. */
  gates: string;
  /** The runs that finished before the tests started. `reused` reused
   * every step of `ok` by naming it. `wide_ok` and `wide_failed` are real
   * size: 96 samples (8 on two lanes), with 3 failing in `wide_failed`.
   * `plots` made a picture, a table, an HTML report, a folder and bytes.
   * `oldest`, which failed, has 49 old runs after it, so it is never on the
   * first page of the list. `interrupted` was taken over by orchestrator-2,
   * which went silent too. */
  runs: Record<"oldest" | "lost" | "interrupted" | "reclaimed" | "big" | "failed" | "fanout" | "ok" | "plots" | "reused" | "wide_ok" | "wide_failed", string>;
  /** Each of those runs' numbers, such as `TOY-DRAFT-3`; `fanout` is
   * `FANOUT-DRAFT-1`, in analysis 1 ("Batch 3 quantification", in ATLAS)
   * and titled "Batch 3". Runs written straight into the history have none. */
  numbers: Partial<Record<keyof Fixture["runs"], string>>;
  /** Image builds written straight into the build history: `ok` made an
   * image on worker-1, `failed` had a stale pixi.lock. Both built `repeat`
   * of toy, with logs in the store. */
  builds: Record<"ok" | "failed", string>;
  /** The run id of a launch that waited for the image `failed` was
   * building, and so never started a run. */
  launch_whose_build_failed: string;
}

/** Where a fixture run's page is: its number in lowercase, or its run ID if
 * it has none. */
export function runAt(name: keyof Fixture["runs"]): string {
  const f = fixture();
  return f.numbers[name]?.toLowerCase() ?? f.runs[name];
}

export function fixture(): Fixture {
  return JSON.parse(readFileSync(join(import.meta.dirname, "../test-results/fixture.json"), "utf8")) as Fixture;
}

export interface RunSummary {
  run_id: string;
  state: string;
  started_ms: number | null;
}

export async function runs(): Promise<RunSummary[]> {
  const res = await fetch(`${fixture().url}/api/v1/runs`);
  const body = (await res.json()) as unknown;
  if (!Array.isArray(body)) throw new Error(`GET /api/v1/runs answered ${res.status}: ${JSON.stringify(body)}`);
  return body as RunSummary[];
}

/** Gates of `held` runs that their tests have not opened. */
const closed = new Set<string>();

// A test that fails before opening its gate leaves no run waiting forever.
test.afterEach(() => {
  for (const gate of closed) writeFileSync(gate, "");
  closed.clear();
});

export interface StartedRun {
  run: string;
  /** Resolves when the run has finished. */
  done: Promise<void>;
  /** Lets a `held` run's step finish (nothing for other pipelines). */
  release: () => void;
  child: ChildProcess;
}

/** Starts a run of a pipeline, and waits until it is in the list of runs.
 * With `folder` it runs the folder, as people do, so that the run's history
 * says which pipeline it ran. */
export async function startRun(name: keyof Fixture["pipelines"], folder = false): Promise<StartedRun> {
  const f = fixture();
  // A fresh param gives the first step a new fingerprint, so its run does
  // not look like the fixture's own.
  const specPath = join(f.pipelines[name], "spec.json");
  const spec = JSON.parse(readFileSync(specPath, "utf8")) as {
    steps: Record<string, { params?: Record<string, unknown>; command?: { script?: string } }>;
  };
  const nonce = `${Date.now()}-${Math.random()}`;
  const first = spec.steps["repeat"];
  if (first) first.params = { ...first.params, nonce };
  // Each held run waits for a gate of its own.
  const gate = join(f.gates, `gate-${nonce}`);
  const script = first?.command?.script;
  const held = script?.includes("--hold-until ") ?? false;
  if (first?.command && script && held) {
    first.command.script = script.replace(/--hold-until \S+/, `--hold-until ${gate}`);
    closed.add(gate);
  }
  const release = () => {
    if (held && closed.delete(gate)) writeFileSync(gate, "");
  };
  writeFileSync(specPath, JSON.stringify(spec, null, 2));
  if (folder) writeFileSync(join(f.pipelines[name], "pipeline.json"), JSON.stringify(spec, null, 2));
  const before = new Set((await runs()).map((r) => r.run_id));
  const child = spawn(f.elrio, ["--store", f.store, "--db", f.db, "run", folder ? "." : "spec.json"], {
    cwd: f.pipelines[name],
    env: { ...process.env, PATH: f.path },
    stdio: "ignore",
  });
  const done = new Promise<void>((resolve) => child.on("close", () => resolve()));
  for (let i = 0; i < 200; i++) {
    const fresh = (await runs()).find((r) => !before.has(r.run_id));
    // Returned once its first step has an attempt, so a page opened now
    // shows that step even when a test stubs the live updates.
    if (fresh && (!first || (await hasAttempt(f.url, fresh.run_id)))) {
      return { run: fresh.run_id, done, release, child };
    }
    await new Promise((r) => setTimeout(r, 100));
  }
  throw new Error(`the run of ${name} never started`);
}

async function hasAttempt(url: string, run: string): Promise<boolean> {
  const response = await fetch(`${url}/api/v1/runs/${run}`);
  if (!response.ok) return false;
  const view = (await response.json()) as { steps?: Record<string, { attempts?: unknown[] }> };
  return (view.steps?.["repeat"]?.attempts?.length ?? 0) > 0;
}

/** Fails the test on any browser error. */
export function noBrowserErrors(page: Page): string[] {
  const errors: string[] = [];
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("console", (m) => {
    if (m.type() === "error") errors.push(m.text());
  });
  return errors;
}

export { expect };

/** Opens `path` on the server with logins, and logs in as `email`. */
export async function signIn(page: Page, path: string, email: string) {
  await page.goto(`${fixture().url_logins}${path}`);
  await page.getByLabel("Email", { exact: true }).fill(email);
  await page.getByRole("button", { name: "Sign in" }).click();
  // Back on elrio's pages. A route set up while the browser is still on its
  // way there sometimes misses the new page's requests: one that a test
  // meant to answer itself then really removed an account.
  await expect(page.getByRole("navigation", { name: "Main" })).toBeVisible();
}

/** Opens the menu of a run's page, which has what is less often used. */
export async function runMenu(page: Page) {
  await page.getByRole("button", { name: "More" }).click();
  await expect(page.getByRole("button", { name: "Copy the run's address" })).toBeVisible();
}

export async function editDetails(page: Page) {
  // It is there once the page knows what this server allows.
  const edit = page.getByRole("button", { name: "Edit details" });
  await expect(async () => {
    if (!(await edit.isVisible())) await page.getByRole("button", { name: "More" }).click();
    await expect(edit).toBeVisible({ timeout: 1_000 });
  }).toPass();
  await edit.click();
}

/** A step of a run, on the run's Steps tab: what is beside the graph. */
export async function openStep(page: Page, step: string) {
  await page.locator(`[data-step="${step}"] > a`).click();
  const details = page.locator(`[data-field="step-details"][data-chosen="${step}"]`);
  await expect(details).toBeVisible();
  return details;
}
