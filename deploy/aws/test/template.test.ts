// The template each release carries (ARCHITECTURE.md §14.7). Run with `pnpm
// test`; no AWS account is needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import * as fs from "fs";
import * as path from "path";
import { BOUNDARY, KEPT } from "../lib/elrio-stack";
import { template, text } from "./stack";

test("the release template has no region, lookup or asset", () => {
  const t = template();
  const all = text(t);
  assert.doesNotMatch(all, /eu-west-1|us-east-1/, "no region");
  assert.doesNotMatch(all, /cdk-hnb659fds|AssetParameters|aws:asset/, "no files of CDK's");
  assert.equal((t.Parameters as Record<string, unknown>).BootstrapVersion, undefined, "no CDK bootstrap");
  assert.equal((t.Resources as Record<string, unknown>).CDKMetadata, undefined);
  // CloudFormation takes a template up to 51,200 bytes inline, so
  // `elrio cloud up` needs no bucket of its own to start from.
  assert.ok(JSON.stringify(t).length < 51_200, `${JSON.stringify(t).length} bytes`);
});

test("every setting is a parameter of the install", () => {
  const params = Object.keys(template().Parameters as Record<string, unknown>);
  for (const p of ["AlertEmail", "AdminEmail", "AdminName", "RequireLogins", "PublicAddress", "ZoneId", "AllowFrom", "MaxWorkers", "LargestWorkerGb", "BudgetUsd", "PublicDataBuckets", "DataBuckets", "Running", "Zones"]) {
    assert.ok(params.includes(p), p);
  }
});

test("every role the setup makes is bounded by elrio-boundary", () => {
  const roles = Object.values(template().Resources as Record<string, { Type: string; Properties: { PermissionsBoundary?: unknown; RoleName?: unknown } }>)
    .filter((r) => r.Type === "AWS::IAM::Role");
  assert.ok(roles.length > 0);
  for (const r of roles) {
    assert.match(text(r.Properties.PermissionsBoundary), new RegExp(`policy/${BOUNDARY}`));
    // Named elrio-machine-…, the only roles elrio-install may pass to machines.
    assert.match(text(r.Properties.RoleName), /elrio-machine-/);
  }
});

test("the command line guards the same resources as the setup", () => {
  const rust = fs.readFileSync(path.join(__dirname, "../../../crates/cli/src/cloud.rs"), "utf8");
  const m = rust.match(/const KEPT: &\[&str\] = &\[([^\]]*)\]/);
  assert.ok(m, "cloud.rs has KEPT");
  const listed = [...m[1].matchAll(/"([^"]+)"/g)].map((x) => x[1]);
  assert.deepEqual(listed, KEPT);
});

test("the network and server go in the install's zones, or the region's first ones", () => {
  // An install made before elrio cloud up (our test install)
  // names its zones, such as eu-west-1a: given as the Zones setting, AWS
  // sees its subnets unchanged and keeps them, where "the region's first
  // zone" would replace them, and the database in them.
  const t = template();
  assert.equal((t.Parameters as Record<string, { Default?: string }>).Zones.Default, "");
  const all = t.Resources as Record<string, { Type: string; Properties: { AvailabilityZone?: unknown } }>;
  const placed = Object.entries(all).filter(([, r]) => r.Type === "AWS::EC2::Subnet" || r.Type === "AWS::EC2::Instance");
  assert.ok(placed.length >= 3, "two subnets and the server");
  for (const [id, r] of placed) {
    const zone = text(r.Properties.AvailabilityZone);
    assert.match(zone, /"Fn::If":\["HasZones",\{"Ref":"Zones"\},\{"Fn::GetAZs":""\}\]/, id);
  }
});

test("every resource carries its CDK path, as the first install's setup did", () => {
  // Without it AWS sees every resource change, and cannot promise that a
  // firewall rule of the database's stays: elrio cloud upgrade would refuse.
  const all = Object.entries(template().Resources as Record<string, { Metadata?: Record<string, unknown> }>);
  // Fn::ForEach's rules are made by AWS, and were not in the first setup.
  for (const [id, r] of all.filter(([id]) => !id.startsWith("Fn::ForEach::"))) {
    assert.match(String(r.Metadata?.["aws:cdk:path"]), /^Elrio\//, id);
  }
});
