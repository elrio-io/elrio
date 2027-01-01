// Each machine runs one elrio version, loaded from the install's own bucket
// (ARCHITECTURE.md §14.7). Run with `pnpm test`; no AWS account
// is needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import { Match } from "aws-cdk-lib/assertions";
import { synth, template, text } from "./stack";

test("a worker can read the version it was started for", () => {
  // The pool tags each worker with its version; the worker reads the tag.
  synth().hasResourceProperties("AWS::EC2::LaunchTemplate", {
    LaunchTemplateData: Match.objectLike({
      MetadataOptions: Match.objectLike({ InstanceMetadataTags: "enabled" }),
    }),
  });
});

test("a package's install script cannot get the machine's AWS rights while an image is built", () => {
  // `docker build` has a network, and packages' install scripts run in it.
  // One hop reaches the machine itself, and no container on it. Amazon
  // Linux's own default is two (ARCHITECTURE.md §6.5).
  const r = Object.values(template().Resources as Record<string, { Type?: string; Properties?: any }>);
  const machines = [
    ...r.filter((x) => x.Type === "AWS::EC2::LaunchTemplate").map((x) => x.Properties.LaunchTemplateData),
    ...r.filter((x) => x.Type === "AWS::EC2::Instance").map((x) => x.Properties),
  ];
  assert.equal(machines.length, 2, "the workers and the server machine");
  for (const m of machines) {
    assert.equal(m.MetadataOptions.HttpPutResponseHopLimit, 1);
    assert.equal(m.MetadataOptions.HttpTokens, "required", "the limit holds only for IMDSv2");
  }
});

test("machines load their version of elrio from the install's bucket, and only from there", () => {
  const t = synth();
  const lts = Object.values(t.findResources("AWS::EC2::LaunchTemplate")).map(text);
  const worker = lts.find((x) => x.includes("elrio-worker"));
  assert.ok(worker, "the workers' launch template");
  assert.match(worker, /tags\/instance\/elrio-version/, "a worker reads its version tag");
  assert.match(worker, /releases\//, "and loads that version from the bucket");
  const [orch] = Object.values(t.findResources("AWS::EC2::Instance"));
  const server = text(orch);
  assert.match(server, /\/elrio\//, "the server machine reads the install's current version");
  assert.match(server, /\/version/);
  assert.match(server, /releases\//);
  assert.match(server, /elrio-pool/);
  // No copy of elrio comes with the template itself.
  assert.doesNotMatch(worker + server, /cdk-hnb659fds|AssetParameters/);
});

test("machines may read the install's current version, and nothing else of its kind", () => {
  const t = synth();
  const policies = text(t.findResources("AWS::IAM::Policy"));
  assert.match(policies, /ssm:GetParameter/);
  assert.match(policies, /parameter\/elrio\/",\{"Ref":"AWS::StackName"\},"\/\*/);
});
