// The elrio-install role (deploy/aws/install-role.json): the one role
// `elrio cloud` works through, made by hand by someone with admin rights
// (ARCHITECTURE.md §14.7). Run with `pnpm test`; no AWS account is needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import * as fs from "fs";
import * as path from "path";
import { BOUNDARY } from "../lib/elrio-stack";
import { template } from "./stack";

type Statement = {
  Sid: string;
  Effect: "Allow" | "Deny";
  Action?: string | string[];
  NotAction?: string[];
  Resource: unknown;
  Condition?: Record<string, Record<string, unknown>>;
};
const file = JSON.parse(fs.readFileSync(path.join(__dirname, "../install-role.json"), "utf8"));
const role = file.Resources.InstallRole.Properties;
const install: Statement[] = role.Policies[0].PolicyDocument.Statement;
const boundary: Statement[] = file.Resources.Boundary.Properties.PolicyDocument.Statement;
const actions = (s: Statement): string[] => [s.Action ?? []].flat();
const allowed = (list: Statement[]) => list.filter((s) => s.Effect === "Allow");
const denied = new Set(install.filter((s) => s.Effect === "Deny").flatMap(actions));

test("the install role cannot delete data or make an admin", () => {
  assert.equal(role.RoleName, "elrio-install");
  assert.equal(file.Resources.Boundary.Properties.ManagedPolicyName, BOUNDARY);
  // Never the data, never the install itself: those are done by hand.
  for (const a of [
    "s3:DeleteBucket", "s3:DeleteObject", "s3:DeleteObjectVersion", "rds:DeleteDBInstance", "rds:DeleteDBSnapshot",
    "rds:DeleteDBInstanceAutomatedBackup", "cognito-idp:DeleteUserPool", "cognito-idp:AdminDeleteUser",
    "secretsmanager:DeleteSecret", "cloudformation:DeleteStack",
  ]) {
    assert.ok(denied.has(a), `${a} is denied`);
  }
  // Nothing that makes a person or a policy, or lifts the boundary.
  for (const a of ["iam:CreateUser", "iam:CreateAccessKey", "iam:CreatePolicyVersion", "iam:DeleteRolePermissionsBoundary", "iam:PutRolePermissionsBoundary", "iam:UpdateAssumeRolePolicy"]) {
    assert.ok(denied.has(a), `${a} is denied`);
  }
  // No wildcard service: each is listed, except the load balancer's, which holds no data.
  for (const s of allowed(install)) {
    for (const a of actions(s)) {
      assert.notEqual(a, "*", s.Sid);
      assert.ok(!a.startsWith("iam:*") && !a.startsWith("s3:*") && !a.startsWith("rds:*"), `${s.Sid}: ${a}`);
    }
  }
  // Roles it makes or changes carry the boundary; it passes only its own
  // machines' roles to machines, and itself to CloudFormation.
  for (const s of allowed(install)) {
    const a = actions(s);
    if (a.some((x) => ["iam:CreateRole", "iam:PutRolePolicy", "iam:AttachRolePolicy"].includes(x))) {
      assert.deepEqual(s.Condition, { StringEquals: { "iam:PermissionsBoundary": { Ref: "Boundary" } } }, s.Sid);
      assert.match(JSON.stringify(s.Resource), /role\/elrio-machine-\*/);
    }
    if (a.includes("iam:PassRole")) {
      assert.match(JSON.stringify(s.Resource), /role\/elrio-(machine-\*|install)"/, s.Sid);
      assert.ok(s.Condition?.StringEquals?.["iam:PassedToService"], `${s.Sid} names the service`);
    }
  }
  // It cannot change itself.
  const self = install.find((s) => s.Sid === "NeverChangeItself");
  assert.ok(self && self.Effect === "Deny");
  assert.deepEqual(self.NotAction, ["iam:PassRole", "iam:GetRole"]);
  // The boundary: what machines need, and no way to make a role or a person.
  for (const s of allowed(boundary)) {
    for (const a of actions(s).filter((x) => x.startsWith("iam:"))) {
      assert.ok(["iam:PassRole", "iam:CreateServiceLinkedRole"].includes(a), `the boundary allows ${a}`);
      assert.ok(s.Condition, `${s.Sid} has a condition`);
    }
    assert.ok(!actions(s).includes("*"));
  }
});

test("the install role fits within AWS's limits on policy size", () => {
  // Inline policies of a role: 10,240 characters, managed policies 6,144,
  // not counting white space.
  const size = (x: unknown) => JSON.stringify(x).replace(/\s/g, "").length;
  assert.ok(size(role.Policies[0].PolicyDocument) < 10_240, `${size(role.Policies[0].PolicyDocument)}`);
  assert.ok(size(file.Resources.Boundary.Properties.PolicyDocument) < 6_144);
});

test("the install role may make every kind of resource the setup has", () => {
  const services = new Set(allowed(install).flatMap(actions).map((a) => a.split(":")[0]));
  const service: Record<string, string> = {
    EC2: "ec2", S3: "s3", RDS: "rds", IAM: "iam", SecretsManager: "secretsmanager", Cognito: "cognito-idp",
    ElasticLoadBalancingV2: "elasticloadbalancing", CertificateManager: "acm", Route53: "route53", Budgets: "budgets",
  };
  const types = new Set(
    Object.values(template().Resources as Record<string, { Type?: string }>).map((r) => r.Type).filter((t): t is string => !!t),
  );
  for (const t of types) {
    const name = t.split("::")[1];
    assert.ok(service[name], `${t} is a service the role knows`);
    assert.ok(services.has(service[name]), `the role may use ${service[name]} for ${t}`);
  }
});

// AWS refuses to make or change a resource whose tags the role may not set,
// and then the whole install or upgrade fails. An update of aws-cdk-lib can
// start tagging another kind of resource, as 2.279.0 did with the budget.
test("the install role may set the tags of every resource that has them", () => {
  const right: Record<string, string> = {
    EC2: "ec2:CreateTags", S3: "s3:PutBucketTagging", RDS: "rds:AddTagsToResource", IAM: "iam:TagRole",
    SecretsManager: "secretsmanager:TagResource", Cognito: "cognito-idp:TagResource",
    ElasticLoadBalancingV2: "elasticloadbalancing:AddTags", CertificateManager: "acm:AddTagsToCertificate",
    Budgets: "budgets:TagResource",
  };
  const mayUse = allowed(install).flatMap(actions);
  const tagged = Object.values(template().Resources as Record<string, { Type: string; Properties?: object }>)
    .filter((r) => Object.keys(r.Properties ?? {}).some((p) => /^(\w*Tags|TagSpecifications)$/.test(p)))
    .map((r) => (r.Type === "AWS::IAM::InstanceProfile" ? "iam:TagInstanceProfile" : right[r.Type.split("::")[1]] ?? `a right to tag ${r.Type}`));
  assert.ok(new Set(tagged).size > 5, `found the tags: ${[...new Set(tagged)]}`);
  for (const need of new Set(tagged)) {
    assert.ok(mayUse.some((a) => a === need || (a.endsWith("*") && need.startsWith(a.slice(0, -1)))), `the role may use ${need}`);
  }
});

// CloudFormation changes a running machine's metadata settings in place, as
// the role. Without this right, an upgrade that changes them fails.
test("the install role may change the server machine's metadata settings", () => {
  const s = allowed(install).find((x) => actions(x).includes("ec2:ModifyInstanceMetadataOptions"));
  assert.ok(s);
  assert.deepEqual(s.Condition, { StringEquals: { "ec2:ResourceTag/project": "elrio" } }, "only elrio's machines");
});
