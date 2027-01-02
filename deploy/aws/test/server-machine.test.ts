// The server machine through changes to the setup (ARCHITECTURE.md §14.7). Run
// with `pnpm test`; no AWS account is needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { template, text } from "./stack";

type Resource = {
  Type: string;
  CreationPolicy?: { ResourceSignal?: { Count?: number; Timeout?: string } };
  Properties: Record<string, unknown> & { Tags?: { Key: string; Value: unknown }[] };
};

function server(): [string, Resource] {
  const found = Object.entries(template().Resources as Record<string, Resource>).filter(([, r]) => r.Type === "AWS::EC2::Instance");
  assert.equal(found.length, 1, "one server machine");
  return found[0];
}

/** The machine's start-up script, with each reference as ${name}. */
function startUp(): string {
  const [, s] = server();
  const data = (s.Properties.UserData as { "Fn::Base64": unknown })["Fn::Base64"];
  const flat = (v: unknown): string => {
    if (typeof v === "string") return v;
    const join = (v as { "Fn::Join"?: [string, unknown[]] })["Fn::Join"];
    return join ? join[1].map(flat).join(join[0]) : `\${${text(v)}}`;
  };
  return flat(data);
}

test("the old server machine is kept until the new one answers", () => {
  // AWS calls a machine made as soon as it starts, minutes before elrio
  // answers on it, and then removes the old one. With a creation policy it
  // waits for the machine's own word, and puts the old setup back if that
  // is a failure or never comes.
  const [id, s] = server();
  assert.equal(s.CreationPolicy?.ResourceSignal?.Count, 1);
  assert.match(s.CreationPolicy?.ResourceSignal?.Timeout ?? "", /^PT\d+M$/);
  const script = startUp();
  // The word is sent however the script ends, with how it ended.
  const trap = script.indexOf("trap exitTrap EXIT");
  assert.ok(trap > 0 && trap < script.indexOf("dnf install"), "before anything that can fail");
  assert.match(script, /cfn-signal .*-e \$exitCode/);
  assert.ok(script.includes(`--resource ${id} `), "for this machine");
  // The last thing the script does is ask elrio serve for its page.
  const starts = script.indexOf("systemctl enable --now elrio-serve");
  assert.ok(starts > 0);
  assert.match(script.slice(starts), /curl -sf .*http:\/\/127\.0\.0\.1:8080\//);
  assert.match(script, /set -euxo pipefail/);
});

test("the load balancer notices the new server machine within half a minute", () => {
  const groups = Object.values(template().Resources as Record<string, Resource>).filter((r) => r.Type === "AWS::ElasticLoadBalancingV2::TargetGroup");
  assert.equal(groups.length, 1);
  const { HealthCheckIntervalSeconds: every, HealthyThresholdCount: times } = groups[0].Properties as Record<string, number>;
  assert.ok(every * times <= 30, `${times} checks, ${every} s apart`);
});

test("no setting is in the server machine's start-up script", () => {
  // The script runs once, when a machine is new. AWS answers a setting that
  // changes inside it by stopping and starting the machine, which ends its
  // runs and applies nothing.
  const [, s] = server();
  const script = text(s.Properties.UserData);
  for (const p of Object.keys(template().Parameters as Record<string, unknown>)) {
    assert.ok(!script.includes(`{"Ref":"${p}"}`), p);
  }
  assert.doesNotMatch(script, /Fn::If/, "nor anything that depends on one");
  // They are the machine's tags, which AWS changes while it runs.
  const tags = Object.fromEntries((s.Properties.Tags ?? []).map((t) => [t.Key, t.Value]));
  assert.deepEqual(tags["elrio-max-workers"], { Ref: "MaxWorkers" });
  assert.deepEqual(tags["elrio-largest-worker-gb"], { Ref: "LargestWorkerGb" });
  assert.deepEqual(tags["elrio-logins"], { Ref: "RequireLogins" });
  assert.match(text(tags["elrio-data-buckets"]), /"Fn::If":\["HasDataBuckets",\{"Fn::Join":\[" "/);
  assert.match(text(tags["elrio-address"]), /"Ref":"PublicAddress"/);
  assert.match(text(tags["elrio-sign-in-front"]), /"Fn::If":\["Anywhere",\{"Ref":"UsersCommandLine/);
  assert.deepEqual(s.Properties.MetadataOptions, { HttpPutResponseHopLimit: 1, HttpTokens: "required", InstanceMetadataTags: "enabled" }, "which the machine can read");
});

test("the first admin is added only while there is none", () => {
  assert.match(startUp(), /elrio accounts add .*--role admin --if-no-admin$/m);
});

/** Runs scripts/elrio-settings.sh with these tags on its machine. */
function settings(tags: Record<string, string>, dir = fs.mkdtempSync(path.join(os.tmpdir(), "elrio-settings-"))) {
  const bin = path.join(dir, "bin");
  fs.mkdirSync(bin, { recursive: true });
  fs.rmSync(path.join(dir, "tags"), { recursive: true, force: true });
  fs.mkdirSync(path.join(dir, "tags"));
  for (const [k, v] of Object.entries(tags)) fs.writeFileSync(path.join(dir, "tags", k), v);
  // The machine's own metadata address: a token, then its tags; a tag that
  // is not there is an error, as curl -f reports it.
  fs.writeFileSync(
    path.join(bin, "curl"),
    `#!/bin/bash\nfor a; do case $a in */api/token) echo token; exit ;; */tags/instance/*) cat "${dir}/tags/\${a##*/}" 2>/dev/null || exit 22; exit ;; esac; done; exit 2\n`,
    { mode: 0o755 },
  );
  fs.writeFileSync(path.join(dir, "pool.base.json"), JSON.stringify({ pool: "elrio", sizes: [] }));
  fs.writeFileSync(path.join(dir, "sign-in"), "--sign-in https://issuer --sign-in-client abc --cognito-user-pool pool_1\n");
  const ran = spawnSync("bash", [path.join(__dirname, "../scripts/elrio-settings.sh")], {
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, ELRIO_ETC: dir },
    encoding: "utf8",
  });
  const read = (f: string) => (fs.existsSync(path.join(dir, f)) ? fs.readFileSync(path.join(dir, f), "utf8") : "");
  return { dir, ran, pool: read("pool.json"), serve: read("serve.env") };
}

const TAGS = { "elrio-max-workers": "4", "elrio-largest-worker-gb": "128", "elrio-logins": "true", "elrio-address": "elrio.example.com", "elrio-sign-in-front": "none", "elrio-data-buckets": "none" };

test("a changed setting takes effect on the machine that is running", () => {
  const before = settings(TAGS);
  assert.equal(before.ran.status, 0, before.ran.stderr);
  assert.deepEqual(JSON.parse(before.pool), { pool: "elrio", sizes: [], max_workers: 4, largest_worker_gb: 128 });
  assert.match(before.serve, /^ELRIO_SERVE_LISTEN='0\.0\.0\.0:8080'$/m);
  assert.match(before.serve, /^ELRIO_SERVE_ARGS='--sign-in https:\/\/issuer .*--address https:\/\/elrio\.example\.com'$/m);

  const after = settings({ ...TAGS, "elrio-max-workers": "9", "elrio-largest-worker-gb": "256", "elrio-address": "none" }, before.dir);
  assert.equal(JSON.parse(after.pool).max_workers, 9);
  assert.equal(JSON.parse(after.pool).largest_worker_gb, 256);
  assert.match(after.serve, /^ELRIO_SERVE_LISTEN='127\.0\.0\.1:8080'$/m);
  assert.match(after.serve, /--address http:\/\/localhost:8080'$/m);

  // Open to anywhere: elrio tells the command line where to sign in first.
  assert.doesNotMatch(before.serve, /--sign-in-front/);
  const front = settings({ ...TAGS, "elrio-sign-in-front": "client1" });
  assert.match(front.serve, /--address https:\/\/elrio\.example\.com --sign-in-front client1'$/m);

  // The team's own buckets, which elrio keeps closed until an admin connects them.
  assert.doesNotMatch(before.serve, /--data-buckets/);
  const buckets = settings({ ...TAGS, "elrio-data-buckets": "lab-data raw.data" });
  assert.equal(buckets.ran.status, 0, buckets.ran.stderr);
  assert.match(buckets.serve, /--data-buckets lab-data,raw\.data'$/m);

  const open = settings({ ...TAGS, "elrio-logins": "false", "elrio-address": "none" });
  assert.match(open.serve, /^ELRIO_SERVE_ARGS=''$/m);
});

test("a setting that cannot be read changes nothing, and never turns logins off", () => {
  const good = settings(TAGS);
  for (const bad of [
    { "elrio-max-workers": "4", "elrio-address": "none" },
    { ...TAGS, "elrio-logins": "" },
    { ...TAGS, "elrio-max-workers": "many" },
    { ...TAGS, "elrio-largest-worker-gb": "" },
    { ...TAGS, "elrio-address": "x' --allow-everyone '" },
    { ...TAGS, "elrio-sign-in-front": "x --allow-launch" },
    { ...TAGS, "elrio-data-buckets": "x' --allow-everyone '" },
    { ...TAGS, "elrio-data-buckets": "*" },
    { ...TAGS, "elrio-data-buckets": "" },
    { ...TAGS, "elrio-logins": "false", "elrio-address": "none", "elrio-data-buckets": "lab-data" },
    // An address is on the internet: never without logins.
    { ...TAGS, "elrio-logins": "false" },
  ]) {
    const got = settings(bad as Record<string, string>, good.dir);
    assert.notEqual(got.ran.status, 0, text(bad));
    assert.equal(got.serve, good.serve);
    assert.equal(got.pool, good.pool);
  }
});

test("the start-up script is one bash can read, within what AWS takes", () => {
  const script = startUp();
  assert.ok(script.length < 16_384, `${script.length} bytes`);
  const file = path.join(fs.mkdtempSync(path.join(os.tmpdir(), "elrio-start-")), "start.sh");
  fs.writeFileSync(file, script.replace(/\$\{\{[^}]*\}\}/g, "x"));
  execFileSync("bash", ["-n", file]);
});
