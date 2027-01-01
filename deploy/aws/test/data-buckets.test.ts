// The team's own buckets that machines may read (ARCHITECTURE.md §14.7): the
// setup's setting, and the same one in the elrio-install role, whose
// boundary an AWS admin widens. Run with `pnpm test`; no AWS account is needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import * as fs from "fs";
import * as path from "path";
import { template } from "./stack";

type Params = Record<string, { Default?: string; AllowedPattern?: string; MaxLength?: number }>;
type Statement = { Sid?: string; Effect: string; Action: string | string[]; Resource: unknown };
type Resource = { Type: string; Condition?: string; Properties: { PolicyDocument: { Statement: unknown[] } } };
const role = JSON.parse(fs.readFileSync(path.join(__dirname, "../install-role.json"), "utf8"));

/** What CloudFormation makes of these functions, with DataBuckets set. */
function made(x: unknown, buckets: string): unknown {
  if (Array.isArray(x)) return x.map((y) => made(y, buckets)).filter((y) => y !== undefined);
  if (x === null || typeof x !== "object") return x;
  const [[fn, arg]] = Object.entries(x);
  if (fn === "Ref" && arg === "DataBuckets") return buckets;
  if (fn === "Ref" && arg === "AWS::NoValue") return undefined;
  if (fn === "Fn::If") {
    const [condition, yes, no] = arg as [string, unknown, unknown];
    assert.equal(condition, "HasDataBuckets");
    return made(buckets === "" ? no : yes, buckets);
  }
  if (fn === "Fn::Split") {
    const [by, s] = arg as [string, unknown];
    return (made(s, buckets) as string).split(by);
  }
  if (fn === "Fn::Join") {
    const [by, parts] = arg as [string, unknown];
    return (made(parts, buckets) as string[]).join(by);
  }
  return Object.fromEntries(Object.entries(x).map(([k, v]) => [k, made(v, buckets)]));
}

const ARNS = ["arn:aws:s3:::lab-data", "arn:aws:s3:::raw.data", "arn:aws:s3:::lab-data/*", "arn:aws:s3:::raw.data/*"];
// A bucket that keeps versions is read by version, which is a right of its own.
const READS = ["s3:GetBucketLocation", "s3:GetObject", "s3:GetObjectVersion", "s3:ListBucket"];

/** They read the named buckets, and do nothing else. */
function readsOnly(statements: Statement[]) {
  assert.deepEqual(statements.flatMap((s) => [s.Action].flat()).sort(), READS);
  assert.deepEqual(statements.flatMap((s) => s.Resource as string[]).sort(), [...ARNS].sort());
  for (const s of statements) {
    const files = [s.Action].flat().includes("s3:GetObject");
    for (const r of s.Resource as string[]) assert.equal(r.endsWith("/*"), files, r);
  }
}

test("an AWS admin opens a bucket to elrio, to read and never to write", () => {
  const all: unknown[] = role.Resources.Boundary.Properties.PolicyDocument.Statement;
  const own = (buckets: string) =>
    (made(all.filter((s) => JSON.stringify(s).includes("DataBuckets")), buckets) as Statement[]);
  readsOnly(own("lab-data,raw.data"));
  // No bucket named: no statement, and no right to every bucket by mistake.
  assert.deepEqual(own(""), []);
  assert.deepEqual(role.Conditions.HasDataBuckets, { "Fn::Not": [{ "Fn::Equals": [{ Ref: "DataBuckets" }, ""] }] });
  // IAM's limit for the boundary, with as many names as the setting takes.
  const longest = Array(4).fill("b".repeat(62)).join(",");
  const size = JSON.stringify(made(role.Resources.Boundary.Properties.PolicyDocument, longest)).length;
  assert.ok(size < 6_144, `${size}`);
});

test("the install reads only the buckets it is told of", () => {
  const t = template() as { Resources: Record<string, Resource>; Conditions: Record<string, unknown> };
  const policies = Object.entries(t.Resources).filter(([id, r]) => r.Type === "AWS::IAM::Policy" && id.startsWith("DataBuckets"));
  assert.equal(policies.length, 1);
  const [, policy] = policies[0];
  // IAM refuses a policy for a bucket with no name, so without one there is none.
  assert.equal(policy.Condition, "HasDataBuckets");
  readsOnly(made(policy.Properties.PolicyDocument.Statement, "lab-data,raw.data") as Statement[]);
});

test("public buckets that keep versions can be read too", () => {
  const all: Statement[] = role.Resources.Boundary.Properties.PolicyDocument.Statement;
  const elsewhere = all.find((s) => s.Sid === "PublicDataInOtherAccounts");
  assert.deepEqual([elsewhere?.Action].flat().sort(), READS);
  const t = template() as { Resources: Record<string, Resource> };
  const reads = Object.values(t.Resources)
    .filter((r) => r.Type === "AWS::IAM::Policy")
    .flatMap((r) => r.Properties.PolicyDocument.Statement as Statement[])
    .filter((s) => JSON.stringify(s.Resource).includes("PublicDataBuckets"));
  assert.deepEqual(reads.flatMap((s) => [s.Action].flat()).sort(), READS);
});

test("a bucket is given by its name alone", () => {
  for (const params of [template().Parameters as Params, role.Parameters as Params]) {
    const { Default, AllowedPattern, MaxLength } = params.DataBuckets;
    assert.equal(Default, "");
    assert.equal(MaxLength, 255, "what a tag of the server machine holds");
    const fits = (s: string) => new RegExp(AllowedPattern ?? "").test(s);
    for (const good of ["", "lab-data", "lab-data,raw.data"]) assert.ok(fits(good), good);
    for (const bad of ["*", "lab-*", "lab-data, raw", "lab-data,", "s3://lab-data", "lab-data/client-a"]) assert.ok(!fits(bad), bad);
  }
});
