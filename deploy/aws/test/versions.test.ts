// Each machine runs one elrio version, loaded from the install's own bucket
// (ARCHITECTURE.md §14.7). Run with `pnpm test`; no AWS account
// is needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import { Match } from "aws-cdk-lib/assertions";
import { synth, text } from "./stack";

test("a worker can read the version it was started for", () => {
  // The pool tags each worker with its version; the worker reads the tag.
  synth().hasResourceProperties("AWS::EC2::LaunchTemplate", {
    LaunchTemplateData: Match.objectLike({
      MetadataOptions: Match.objectLike({ InstanceMetadataTags: "enabled" }),
    }),
  });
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
