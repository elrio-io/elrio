// How long a worker machine may stay on (ARCHITECTURE.md §20.3): a
// day, or up to 3 days while a step runs. Run with `pnpm test`; no AWS
// account is needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { template, text } from "./stack";

/** A worker machine a day old: what its commands answer, and what it did. */
class Machine {
  readonly dir = fs.mkdtempSync(path.join(os.tmpdir(), "elrio-age-"));
  constructor(worker: { pid: string; containers: string; aws?: number }) {
    const bin = path.join(this.dir, "bin");
    fs.mkdirSync(bin);
    const did = path.join(this.dir, "did");
    fs.writeFileSync(did, "");
    const command = (name: string, body: string) => fs.writeFileSync(path.join(bin, name), `#!/bin/bash\n${body}\n`, { mode: 0o755 });
    command("systemctl", `cat ${this.dir}/pid`);
    command("docker", `cat ${this.dir}/containers`);
    command("shutdown", `echo "shutdown $*" >> ${did}`);
    command("aws", `echo "aws $*" >> ${did}; exit ${worker.aws ?? 0}`);
    this.set(worker);
  }
  set(worker: { pid: string; containers: string }): void {
    fs.writeFileSync(path.join(this.dir, "pid"), worker.pid);
    fs.writeFileSync(path.join(this.dir, "containers"), worker.containers);
  }
  /** Ten minutes pass; what the machine did. `kill` is bash's own, so the script inherits a function in its place. */
  tick(): string[] {
    const did = path.join(this.dir, "did");
    fs.writeFileSync(did, "");
    const ran = spawnSync("bash", [path.join(__dirname, "../scripts/elrio-worker-age.sh")], {
      env: {
        ...process.env,
        PATH: `${this.dir}/bin:${process.env.PATH}`,
        ELRIO_RUN_DIR: path.join(this.dir, "run"),
        AWS_REGION: "xx-test-1",
        INSTANCE_ID: "i-1",
        "BASH_FUNC_kill%%": `() { echo "kill $*" >> ${did}; }`,
      },
      encoding: "utf8",
    });
    assert.equal(ran.error, undefined);
    return fs.readFileSync(did, "utf8").trim().split("\n");
  }
}

const TAG = "aws ec2 create-tags --region xx-test-1 --resources i-1 --tags Key=elrio-finishing,Value=true";

test("a worker machine a day old finishes the step it is running, and takes no more", () => {
  const m = new Machine({ pid: "42", containers: "abc" });
  assert.deepEqual(m.tick(), [TAG, "kill -TERM 42"], "asked to finish, not ended");
  // A day of the same step: nothing ends it.
  for (let i = 0; i < 144; i++) assert.deepEqual(m.tick(), [TAG]);
  // Its results are being saved: not stuck yet.
  m.set({ pid: "42", containers: "" });
  assert.deepEqual(m.tick(), [TAG]);
  // The worker has left.
  m.set({ pid: "0", containers: "" });
  assert.deepEqual(m.tick(), ["shutdown -h now"]);
});

test("a stuck worker machine is shut down an hour after its day", () => {
  const m = new Machine({ pid: "42", containers: "" });
  for (let i = 0; i < 6; i++) assert.ok(!m.tick().includes("shutdown -h now"), `after ${i * 10} minutes`);
  assert.ok(m.tick().includes("shutdown -h now"));
});

test("a step goes on when AWS does not answer the machine", () => {
  const m = new Machine({ pid: "42", containers: "abc", aws: 255 });
  assert.deepEqual(m.tick(), [TAG, "kill -TERM 42"]);
  assert.deepEqual(m.tick(), [TAG], "asked again");
});

test("every worker machine ends after 3 days, and is checked from its first day on", () => {
  const all = Object.values(template().Resources as Record<string, { Type: string }>);
  const worker = text(all.filter((r) => r.Type === "AWS::EC2::LaunchTemplate").find((r) => text(r).includes("elrio worker")));
  assert.match(worker, /shutdown -h \+4320/, "3 days in minutes");
  assert.doesNotMatch(worker, /shutdown -h \+1440/);
  assert.match(worker, /OnBootSec=24h/);
  assert.match(worker, /OnUnitActiveSec=10min/);
  assert.match(worker, /systemctl enable --now elrio-worker-age.timer/);
  // The pool keeps to the same hours.
  const server = text(all.find((r) => r.Type === "AWS::EC2::Instance"));
  assert.match(server, /max_age_hours\\+":24/);
  assert.match(server, /max_busy_hours\\+":72/);
});
