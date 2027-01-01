// The install's data is never deleted with its setup, nor by `elrio cloud
// down` (ARCHITECTURE.md §14.7): the
// S3 bucket, the database and the people's accounts are kept, and the
// database keeps daily backups. Run with `pnpm test`; no AWS account is
// needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import { KEPT } from "../lib/elrio-stack";
import { synth } from "./stack";

type Resource = { Type: string; Condition?: string; DeletionPolicy?: string; UpdateReplacePolicy?: string };

function resources(): Record<string, Resource> {
  return synth().toJSON().Resources as Record<string, Resource>;
}

test("the data is kept when the setup is deleted", () => {
  const t = synth();
  for (const type of ["AWS::S3::Bucket", "AWS::RDS::DBInstance", "AWS::SecretsManager::Secret", "AWS::Cognito::UserPool"]) {
    const found = Object.entries(t.findResources(type));
    assert.ok(found.length > 0, `there is a ${type}`);
    for (const [id, r] of found) {
      const res = r as Resource;
      assert.equal(res.DeletionPolicy, "Retain", `${id} is kept when the setup is deleted`);
      assert.equal(res.UpdateReplacePolicy, "Retain", `${id} is kept if a change would replace it`);
    }
  }
  // Nothing empties the bucket: no custom resource deletes its files.
  assert.equal(Object.keys(t.findResources("Custom::S3AutoDeleteObjects")).length, 0);
});

test("the database keeps daily backups for 7 days", () => {
  synth().hasResourceProperties("AWS::RDS::DBInstance", { BackupRetentionPeriod: 7 });
});

test("cloud down keeps the bucket, the accounts and the database", () => {
  // `elrio cloud down` sets Running to false. Everything that depends on
  // it goes; the data, and the network the database sits in, never do.
  const all = resources();
  for (const [id, r] of Object.entries(all)) {
    if (KEPT.some((k) => id.startsWith(k))) {
      assert.equal(r.Condition, undefined, `${id} is there whether or not the install is running`);
    }
  }
  const gone = (type: string) =>
    Object.entries(all).filter(([, r]) => r.Type === type).map(([id, r]) => [id, r.Condition]);
  for (const [id, condition] of [
    ...gone("AWS::EC2::Instance"),
    ...gone("AWS::EC2::LaunchTemplate"),
    ...gone("AWS::IAM::InstanceProfile"),
    ...gone("AWS::ElasticLoadBalancingV2::LoadBalancer"),
    ...gone("AWS::ElasticLoadBalancingV2::Listener"),
    ...gone("AWS::ElasticLoadBalancingV2::TargetGroup"),
    ...gone("AWS::Route53::RecordSet"),
  ]) {
    assert.ok(["IsRunning", "Serving"].includes(String(condition)), `${id} goes with cloud down (${condition})`);
  }
});

test("the list of what an upgrade may never replace names real resources", () => {
  // crates/cli/src/cloud.rs refuses changes to resources whose IDs start
  // with these; each must match something, or the guard guards nothing.
  const ids = Object.keys(resources());
  for (const k of KEPT) {
    assert.ok(ids.some((id) => id.startsWith(k)), `${k} matches a resource`);
  }
  for (const id of ["Store1D2A845B", "Db5D02A0A9", "Users0A0EEA89", "FirstAdmin", "Vpc8378EB38"]) {
    assert.ok(ids.includes(id), `${id}: the first install has it under this name`);
  }
});

test("the database cannot be deleted until someone switches its protection off", () => {
  synth().hasResourceProperties("AWS::RDS::DBInstance", { DeletionProtection: true });
});

type Rule = Record<string, unknown> & { Status: string; TagFilters?: unknown; Prefix?: unknown };

function rules(): Rule[] {
  const buckets = Object.values(synth().findResources("AWS::S3::Bucket"));
  assert.equal(buckets.length, 1);
  const props = buckets[0].Properties as {
    VersioningConfiguration?: unknown;
    LifecycleConfiguration: { Rules: Rule[] };
  };
  assert.deepEqual(props.VersioningConfiguration, { Status: "Enabled" });
  return props.LifecycleConfiguration.Rules.filter((r) => r.Status === "Enabled");
}

test("a deleted or replaced file can be got back for 90 days", () => {
  const old = rules().filter((r) => r.NoncurrentVersionExpiration && !r.TagFilters);
  assert.deepEqual(old.map((r) => r.NoncurrentVersionExpiration), [{ NoncurrentDays: 90 }]);
  // No rule ends a file that is in use, or an old copy any sooner.
  for (const r of rules()) {
    for (const p of ["ExpirationInDays", "ExpirationDate", "NoncurrentVersionExpirationInDays"]) {
      assert.equal(r[p], undefined, p);
    }
  }
});

test("a file that a cleanup deleted can be got back for 7 days", () => {
  const sooner = rules().filter((r) => r.TagFilters);
  assert.equal(sooner.length, 1);
  // crates/cas/src/s3raw.rs puts this tag on a file before it deletes it.
  assert.deepEqual(sooner[0].TagFilters, [{ Key: "elrio", Value: "cleaned-up" }]);
  assert.deepEqual(sooner[0].NoncurrentVersionExpiration, { NoncurrentDays: 7 });
});

test("the machines cannot delete a file's old copies", () => {
  // Otherwise a fault in elrio, or a broken-into worker, could delete a file
  // for good, and keeping old copies would protect nothing.
  type Statement = { Effect: string; Action: string | string[]; Resource: unknown };
  const store = Object.keys(synth().findResources("AWS::S3::Bucket"))[0];
  const all = Object.values(synth().findResources("AWS::IAM::Policy")).flatMap(
    (p) => p.Properties.PolicyDocument.Statement as Statement[],
  );
  const denied = all.filter((s) => s.Effect === "Deny" && [s.Action].flat().includes("s3:DeleteObjectVersion"));
  assert.equal(denied.length, 1);
  assert.deepEqual(denied[0].Resource, { "Fn::Join": ["", [{ "Fn::GetAtt": [store, "Arn"] }, "/*"]] });
  // Nor give one that is deleted already the tag that ends it sooner.
  assert.ok([denied[0].Action].flat().includes("s3:PutObjectVersionTagging"));
  // Nor change how long they are kept, or stop keeping them.
  for (const a of all.filter((s) => s.Effect === "Allow").flatMap((s) => [s.Action].flat())) {
    assert.ok(!/^(\*|s3:\*|s3:Put\*|s3:PutBucket.*|s3:PutLifecycle.*)$/.test(a), a);
  }
});
