// The public address (ARCHITECTURE.md §19): a load balancer with
// HTTPS in front of the orchestrator's elrio serve, reachable only from the
// listed addresses, and the orchestrator reachable only from it. Whether
// there is one is a setting of the install (PublicAddress), so these check
// the template's conditions. Run with `pnpm test`; no AWS account is needed.
import { test } from "node:test";
import * as assert from "node:assert/strict";
import { Match } from "aws-cdk-lib/assertions";
import { synth, template, text } from "./stack";

type Rule = { CidrIp?: unknown; Description?: string };
type Resource = {
  Type: string;
  Condition?: string;
  Properties?: { SecurityGroupIngress?: Rule[]; SecurityGroupEgress?: Rule[]; GroupDescription?: string; Description?: string };
};

function resources(): Record<string, Resource> {
  return template().Resources as Record<string, Resource>;
}

test("without an address there is no load balancer, and the orchestrator takes no traffic", () => {
  const all = resources();
  const lbs = Object.values(all).filter((r) => r.Type === "AWS::ElasticLoadBalancingV2::LoadBalancer");
  assert.equal(lbs.length, 1);
  assert.equal(lbs[0].Condition, "Serving", "only with an address, while the install runs");
  const conditions = template().Conditions as Record<string, unknown>;
  assert.equal(text(conditions.HasAddress), text({ "Fn::Not": [{ "Fn::Equals": [{ Ref: "PublicAddress" }, ""] }] }));
  // No security group opens a machine to the internet by itself.
  for (const r of Object.values(all)) {
    for (const rule of r.Properties?.SecurityGroupIngress ?? []) {
      assert.equal(rule.CidrIp, undefined, "no rule opens a machine to the internet");
    }
  }
});

test("the address is served over https by a load balancer with an amazon certificate", () => {
  const t = synth();
  t.hasResourceProperties("AWS::ElasticLoadBalancingV2::LoadBalancer", { Scheme: "internet-facing" });
  t.hasResourceProperties("AWS::CertificateManager::Certificate", {
    DomainName: { Ref: "PublicAddress" },
    ValidationMethod: "DNS",
    DomainValidationOptions: [Match.objectLike({ HostedZoneId: { Ref: "ZoneId" } })],
  });
  t.hasResourceProperties("AWS::ElasticLoadBalancingV2::Listener", { Port: 443, Protocol: "HTTPS" });
  // Plain http only sends people to https.
  t.hasResourceProperties("AWS::ElasticLoadBalancingV2::Listener", {
    Port: 80,
    DefaultActions: [Match.objectLike({ Type: "redirect", RedirectConfig: Match.objectLike({ Protocol: "HTTPS" }) })],
  });
  t.hasResourceProperties("AWS::Route53::RecordSet", {
    Name: { "Fn::Join": ["", [{ Ref: "PublicAddress" }, "."]] },
    HostedZoneId: { Ref: "ZoneId" },
    Type: "A",
  });
});

test("only the listed addresses reach the load balancer", () => {
  // One rule per listed address and port, made by AWS from the AllowFrom
  // setting, and only with an address.
  const each = resources()["Fn::ForEach::AllowedAddresses"] as unknown as [string, unknown, Record<string, Resource & { Properties: Record<string, unknown> }>];
  assert.ok(each, "a rule for each allowed address");
  assert.equal(each[0], "Cidr");
  assert.deepEqual(each[1], { Ref: "AllowFrom" });
  const rules = Object.values(each[2]);
  assert.deepEqual(rules.map((r) => r.Properties.FromPort).sort(), [443, 80]);
  for (const r of rules) {
    assert.equal(r.Type, "AWS::EC2::SecurityGroupIngress");
    assert.equal(r.Condition, "HasAddress");
    assert.deepEqual(r.Properties.CidrIp, { Ref: "Cidr" });
    assert.match(text(r.Properties.GroupId), /AddressSg/);
  }
  assert.ok(template().Transform === "AWS::LanguageExtensions", "AWS expands Fn::ForEach");
});

type Action = { Type: string; Order?: number; [config: string]: unknown };
type RuleProperties = { Priority: number; Conditions: unknown[]; Actions: Action[] };

/** The https listener's default actions: open to anywhere, and with a list. */
function byDefault(): { anywhere: Action[]; list: Action[] } {
  const listeners = Object.values(resources()).filter((r) => r.Type === "AWS::ElasticLoadBalancingV2::Listener");
  const https = listeners.map((l) => l.Properties as unknown as { Port: number; DefaultActions: { "Fn::If": [string, Action[], Action[]] } }).find((l) => l.Port === 443);
  const [condition, anywhere, list] = https!.DefaultActions["Fn::If"];
  assert.equal(condition, "Anywhere");
  return { anywhere, list };
}

test("open to anywhere, every request is checked by AWS before it reaches elrio", () => {
  const conditions = template().Conditions as Record<string, unknown>;
  assert.equal(text(conditions.Anywhere), text({ "Fn::Equals": [{ "Fn::Join": [",", { Ref: "AllowFrom" }] }, "0.0.0.0/0"] }));
  assert.equal(text(conditions.Checking), text({ "Fn::And": [{ Condition: "Serving" }, { Condition: "Anywhere" }] }));
  const rules = Object.values(resources()).filter((r) => r.Type === "AWS::ElasticLoadBalancingV2::ListenerRule");
  assert.deepEqual(rules.map((r) => r.Condition), ["Checking", "Checking"]);
  const sorted = rules.map((r) => r.Properties as unknown as RuleProperties).sort((a, b) => a.Priority - b.Priority);
  for (const actions of [...sorted.map((r) => r.Actions), byDefault().anywhere]) {
    assert.equal(actions.length, 2);
    assert.match(actions[0].Type, /^(jwt-validation|authenticate-cognito)$/);
    assert.equal(actions[1].Type, "forward");
    assert.ok(actions[0].Order! < actions[1].Order!, "checked first");
  }
  // A page signs in again; what a page asks for in the background cannot.
  assert.match(text(byDefault().anywhere), /"OnUnauthenticatedRequest":"authenticate"/);
  assert.match(text(sorted[1].Conditions), /\/api\/\*/);
  assert.match(text(sorted[1].Actions), /"OnUnauthenticatedRequest":"deny"/);
  // The command line and agents: only an access token of their own client.
  assert.match(text(sorted[0].Conditions), /"HttpHeaderName":"Authorization","Values":\["Bearer \*"\]/);
  const jwt = sorted[0].Actions[0].JwtValidationConfig as { AdditionalClaims: { Name: string; Values: unknown[] }[] };
  assert.deepEqual(jwt.AdditionalClaims.map((c) => c.Name), ["token_use", "client_id"]);
  assert.deepEqual(jwt.AdditionalClaims[0].Values, ["access"]);
  assert.match(text(jwt.AdditionalClaims[1].Values), /UsersCommandLine/);
});

test("with a list of addresses, the load balancer passes requests on as before", () => {
  assert.deepEqual(byDefault().list.map((a) => a.Type), ["forward"]);
  // The listener keeps its name: another would be a second one on port 443, which AWS refuses.
  assert.ok(resources().AddressLbHttps1652EDD1);
});

test("the checks are there before the load balancer is opened to anywhere", () => {
  const each = resources()["Fn::ForEach::AllowedAddresses"] as unknown as [string, unknown, Record<string, { DependsOn: string[] }>];
  for (const rule of Object.values(each[2])) {
    assert.deepEqual(rule.DependsOn, ["AddressLbHttps1652EDD1", "AgentsSignIn", "ApiSignIn"]);
  }
});

test("open to anywhere, everyone needs an authenticator app", () => {
  const pool = Object.values(resources()).find((r) => r.Type === "AWS::Cognito::UserPool")!.Properties as Record<string, unknown>;
  assert.deepEqual(pool.MfaConfiguration, { "Fn::If": ["Anywhere", "ON", "OFF"] });
  assert.deepEqual(pool.EnabledMfas, { "Fn::If": ["Anywhere", ["SOFTWARE_TOKEN_MFA"], { Ref: "AWS::NoValue" }] });
});

test("no loop shares a name with anything else in the template, which AWS refuses", () => {
  // AWS refused the template on 2026-12-21 for a loop named AllowFrom, like
  // a setting, then for one named Address, like an output; synth alone
  // never catches either.
  const t = template() as Record<string, Record<string, unknown> | undefined>;
  const names = ["Parameters", "Conditions", "Mappings", "Rules", "Outputs", "Resources"].flatMap((part) => Object.keys(t[part] ?? {}));
  const loops = Object.entries(resources()).filter(([id]) => id.startsWith("Fn::ForEach::"));
  assert.ok(loops.length > 0);
  for (const [id, each] of loops) {
    const name = id.slice("Fn::ForEach::".length);
    const item = (each as unknown as [string])[0];
    assert.ok(!names.includes(name), `the loop ${name} is named like something else`);
    assert.ok(!names.includes(item), `the loop ${name}'s item ${item} is named like something else`);
  }
});

test("the orchestrator takes elrio serve's traffic from the load balancer only", () => {
  const t = synth();
  const rules = t.findResources("AWS::EC2::SecurityGroupIngress", {
    Properties: { FromPort: 8080, ToPort: 8080 },
  });
  const all = Object.values(rules) as { Properties: { SourceSecurityGroupId?: unknown; CidrIp?: string } }[];
  assert.equal(all.length, 1);
  assert.ok(all[0].Properties.SourceSecurityGroupId, "from the load balancer's security group");
  assert.equal(all[0].Properties.CidrIp, undefined);
});

test("signing in returns people to the address, and elrio serve knows it", () => {
  const t = synth();
  const client = text(t.findResources("AWS::Cognito::UserPoolClient"));
  assert.match(client, /HasAddress/);
  assert.match(client, /\/sign-in\/done/);
  // The machine reads the address from its tags; what elrio serve gets from
  // them is in server-machine.test.ts.
  const data = text(t.findResources("AWS::EC2::Instance"));
  assert.match(data, /--sign-in-client /);
  assert.match(data, /elrio-address/);
});

test("an address needs logins and its hosted zone", () => {
  const rule = text((template().Rules as Record<string, unknown>).AddressNeedsLogins);
  assert.match(rule, /RequireLogins/);
  assert.match(rule, /ZoneId/);
});

test("every security group's description is one EC2 accepts", () => {
  // EC2 refuses other characters at deploy time (the deploy of 2026-12-16
  // failed on an apostrophe), which synth alone never catches.
  const allowed = /^[a-zA-Z0-9. _\-:/()#,@[\]+=&;{}!$*]{0,255}$/;
  const all = resources();
  const each = all["Fn::ForEach::AllowedAddresses"] as unknown as [string, unknown, Record<string, Resource>];
  let checked = 0;
  for (const [id, r] of [...Object.entries(all), ...Object.entries(each[2])]) {
    if (!r.Type?.startsWith("AWS::EC2::SecurityGroup")) continue;
    const p = r.Properties ?? {};
    const texts = [p.GroupDescription, p.Description, ...[...(p.SecurityGroupIngress ?? []), ...(p.SecurityGroupEgress ?? [])].map((x) => x.Description)];
    for (const t of texts.filter((x): x is string => x !== undefined)) {
      assert.match(t, allowed, `${id}'s description`);
      checked += 1;
    }
  }
  assert.ok(checked > 8, `only ${checked} descriptions found`);
});
