// The sizes of worker machine (ARCHITECTURE.md §14.3). Run with `pnpm test`;
// no AWS account is needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { SIZES } from "../lib/elrio-stack";
import { template, text } from "./stack";

type Resource = { Type: string; Properties: Record<string, unknown> };

function resources(): Resource[] {
  return Object.values(template().Resources as Record<string, Resource>);
}

/** The lines of the workers' start-up script from `first` to `last`. */
function startUp(first: RegExp, last: RegExp): string {
  const worker = resources().find((r) => r.Type === "AWS::EC2::LaunchTemplate" && text(r).includes("elrio worker"))!;
  const data = worker.Properties.LaunchTemplateData as { UserData: { "Fn::Base64": { "Fn::Join": [string, unknown[]] } } };
  const parts = data.UserData["Fn::Base64"]["Fn::Join"][1];
  const lines = parts.map((p) => (typeof p === "string" ? p : "REF")).join("").split("\n");
  const from = lines.findIndex((l) => first.test(l));
  const to = lines.findIndex((l) => last.test(l));
  assert.ok(from >= 0 && to >= from, `${first} … ${last}`);
  return lines.slice(from, to + 1).join("\n");
}

/** What elrio worker is started with on a machine with these tags. */
function workerArgs(tags: Record<string, string>): string[] {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "elrio-size-"));
  const env = path.join(dir, "env");
  fs.writeFileSync(env, "INSTANCE_ID='i-1'\nELRIO_MEMORY_GB='29.9'\n");
  for (const [k, v] of Object.entries(tags)) fs.writeFileSync(path.join(dir, k), v);
  const curl = `#!/bin/bash\nfor a; do case $a in */tags/instance/*) cat "${dir}/\${a##*/}" 2>/dev/null || exit 22; exit ;; esac; done; exit 2\n`;
  fs.writeFileSync(path.join(dir, "curl"), curl, { mode: 0o755 });
  const sizes = startUp(/^size\(\)/, /^\[ -z "\$SMALLER"/).replaceAll("/etc/elrio/env", env);
  const start = startUp(/^ExecStart=.*elrio worker /, /^ExecStart=.*elrio worker /).replace("ExecStart=/usr/local/bin/elrio", "printf '%s\\n'");
  const ran = spawnSync("bash", ["-euo", "pipefail", "-c", `IMDS=t\n${sizes}\nset +u; . ${env}\n${start}`], {
    env: { ...process.env, PATH: `${dir}:${process.env.PATH}` },
    encoding: "utf8",
  });
  assert.equal(ran.status, 0, ran.stderr);
  return ran.stdout.trim().split("\n");
}

test("a worker counts the memory that the pool tagged its machine with", () => {
  const large = workerArgs({ "elrio-steps-memory-mb": "58000", "elrio-smaller-size": "8:29000" });
  assert.deepEqual(large.slice(0, 8), ["worker", "--id", "i-1", "--memory-gb", "58.000", "--only-what-fits", "--smaller-size", "8:29000"]);
  const small = workerArgs({ "elrio-steps-memory-mb": "29050" });
  assert.deepEqual(small.slice(3, 7), ["--memory-gb", "29.050", "--only-what-fits", "--lease"]);
  // Launched by hand, without a size: what it measured.
  assert.deepEqual(workerArgs({}).slice(3, 7), ["--memory-gb", "29.9", "--only-what-fits", "--lease"]);
});

test("the server machine has every size, smallest first, and the setting names them all", () => {
  const server = text(resources().find((r) => r.Type === "AWS::EC2::Instance"));
  for (const s of SIZES) {
    assert.ok(server.includes(s.machine_types[0]), s.machine_types[0]);
    // The machine must have it: 6% less than its name says is the system's.
    assert.ok(s.steps_memory_mb * 1024 ** 2 < s.memory_gb * 1024 ** 3 * 0.94, `${s.memory_gb} GB`);
  }
  for (const [small, large] of SIZES.slice(1).map((s, i) => [SIZES[i], s])) {
    assert.ok(small.steps_memory_mb < large.steps_memory_mb && small.cpus <= large.cpus);
  }
  const p = (template().Parameters as Record<string, { Default: number; AllowedValues: string[] }>).LargestWorkerGb;
  assert.equal(p.Default, 128);
  assert.deepEqual(p.AllowedValues, SIZES.map((s) => String(s.memory_gb)));
  const rust = fs.readFileSync(path.join(__dirname, "../../../crates/cli/src/cloud.rs"), "utf8");
  const listed = rust.match(/value_parser = \[([^\]]*)\]\)\]\s*pub largest_worker_gb/)!;
  assert.deepEqual([...listed[1].matchAll(/"(\d+)"/g)].map((m) => m[1]), p.AllowedValues);
});
