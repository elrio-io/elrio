import * as fs from "fs";
import * as path from "path";
import * as cdk from "aws-cdk-lib";
import { Construct } from "constructs";
import * as acm from "aws-cdk-lib/aws-certificatemanager";
import * as budgets from "aws-cdk-lib/aws-budgets";
import * as cognito from "aws-cdk-lib/aws-cognito";
import * as ec2 from "aws-cdk-lib/aws-ec2";
import * as elbv2 from "aws-cdk-lib/aws-elasticloadbalancingv2";
import * as targets from "aws-cdk-lib/aws-elasticloadbalancingv2-targets";
import * as iam from "aws-cdk-lib/aws-iam";
import * as rds from "aws-cdk-lib/aws-rds";
import * as route53 from "aws-cdk-lib/aws-route53";
import * as route53targets from "aws-cdk-lib/aws-route53-targets";
import * as s3 from "aws-cdk-lib/aws-s3";

/**
 * The install's settings are the template's parameters
 * (ARCHITECTURE.md §14.7): `elrio cloud up` asks for
 * them, and `elrio cloud upgrade` keeps them unless told otherwise. Nothing
 * about an install is fixed when the template is made, so one template, a
 * file of each release, sets up elrio in any account and region.
 */
export type ElrioStackProps = cdk.StackProps;

/** Names of S3 buckets, with commas between them, or nothing. */
const BUCKETS = "^$|^[a-z0-9][a-z0-9.-]{1,61}[a-z0-9](,[a-z0-9][a-z0-9.-]{1,61}[a-z0-9])*$";

/** The name of the policy that bounds every role the setup makes (install-role.json). */
export const BOUNDARY = "elrio-boundary";

/**
 * The start of the logical ID of every resource that holds the install's
 * data, or the network the database sits in: `elrio cloud upgrade` refuses
 * a change that would replace or remove any of them (crates/cli/src/cloud.rs
 * keeps the same list).
 */
export const KEPT = ["Store", "Db", "ElrioDbSecret", "Users", "FirstAdmin", "Vpc"];

/** What AllowFrom holds when every address may reach the install (crates/cli/src/cloud.rs writes it). */
export const ANYWHERE = "0.0.0.0/0";

/** The condition for the load balancer's check of sign-ins: open to anywhere, and running. */
const CHECKING = "Checking";

/**
 * How long a deleted or replaced file can still be got back, in days: a
 * mistake with results that are rarely opened can go unnoticed for weeks.
 * After that the old copy is gone, so that deleting files does free storage.
 */
export const OLD_COPIES_DAYS = 90;

/**
 * The same for a file that cleaning up a run deleted, which elrio tags first.
 * These are large and someone chose to delete them, so the storage is freed
 * sooner (ARCHITECTURE.md §16.9).
 */
export const CLEANED_UP_DAYS = 7;

/**
 * A fragment of the template that CDK has no construct for: AWS's own
 * `Fn::ForEach`, which makes one resource per item of a list parameter.
 */
class ForEach extends cdk.CfnElement {
  constructor(
    scope: Construct,
    id: string,
    private readonly over: { name: string; item: string; list: string; resources: Record<string, unknown> },
  ) {
    super(scope, id);
  }

  _toCloudFormation(): object {
    return {
      Resources: {
        [`Fn::ForEach::${this.over.name}`]: [this.over.item, { Ref: this.over.list }, this.over.resources],
      },
    };
  }
}

/**
 * Every CloudFormation resource under `scope` exists only when `condition`
 * holds, including those CDK adds late, such as the orchestrator's launch
 * template for IMDSv2: so an aspect, run after CDK's own.
 */
function onlyIf(scope: Construct, condition: cdk.CfnCondition): void {
  cdk.Aspects.of(scope).add(
    {
      visit(node) {
        if (node instanceof cdk.CfnResource) {
          node.cfnOptions.condition = condition;
        }
      },
    },
    { priority: cdk.AspectPriority.READONLY },
  );
}

/**
 * How far a machine's metadata service, which hands out the machine's AWS
 * rights, answers: to the machine, and to no container on it. Packages'
 * install scripts run in one with a network while an image is built
 * (ARCHITECTURE.md §6.5). Amazon Linux's own default is 2.
 */
const METADATA_HOPS = 1;

/** AWS's machines with 8 GB of memory for each processor. */
const MEMORY_RICH = ["r6i", "r6a", "r7i", "r5", "r5a"];

/**
 * The sizes of worker machine, smallest first (ARCHITECTURE.md §14.3): a step
 * gets the smallest that fits it. `steps_memory_mb` is what steps get, about
 * 90% of what the machine has left beside its system. Each has twice as much
 * as the one before. x86, because biocontainers are amd64-only.
 */
export const SIZES = [
  { memory_gb: 32, cpus: 8, steps_memory_mb: 29_000, machine_types: types("2xlarge", ["m6i", "m6a", "m7i", "m5", "m5a"]) },
  { memory_gb: 64, cpus: 8, steps_memory_mb: 58_000, machine_types: types("2xlarge", MEMORY_RICH) },
  { memory_gb: 128, cpus: 16, steps_memory_mb: 116_000, machine_types: types("4xlarge", MEMORY_RICH) },
  { memory_gb: 256, cpus: 32, steps_memory_mb: 232_000, machine_types: types("8xlarge", MEMORY_RICH) },
];

function types(size: string, families: string[]): string[] {
  return families.map((f) => `${f}.${size}`);
}

/** A file of scripts/, for a machine's start-up script. */
function script(name: string): string {
  return fs.readFileSync(path.join(__dirname, "../scripts", name), "utf8").trimEnd();
}

/**
 * A worker pool for `elrio` (ARCHITECTURE.md §14): an S3 store, Postgres for
 * the event log and queue, spot workers that the orchestrator launches and
 * that end themselves when idle, and a small orchestrator, reached through
 * Session Manager or a public address. No NAT gateway.
 *
 * The template has no region, no lookups and no files of its own
 * (ARCHITECTURE.md §14.7): machines load elrio from
 * the install's bucket, where `elrio cloud up` and `upgrade` copy it.
 */
export class ElrioStack extends cdk.Stack {
  constructor(scope: Construct, id: string, props: ElrioStackProps = {}) {
    super(scope, id, props);
    // Fn::ForEach, for the allowed addresses.
    this.addTransform("AWS::LanguageExtensions");

    // The install's settings.
    const alertEmail = new cdk.CfnParameter(this, "AlertEmail", {
      description: "Budget alerts go to this address.",
      allowedPattern: "^[^\\s'@]+@[^\\s'@]+$",
    });
    const adminEmail = new cdk.CfnParameter(this, "AdminEmail", {
      description: "The first admin's email address: Cognito emails them an invite.",
      allowedPattern: "^[^\\s'@]+@[^\\s'@]+$",
    });
    const adminName = new cdk.CfnParameter(this, "AdminName", {
      description: "The first admin's name.",
      allowedPattern: "^[^'\\r\\n]{1,100}$",
    });
    const logins = new cdk.CfnParameter(this, "RequireLogins", {
      description: "Whether people sign in to elrio serve (true or false).",
      allowedValues: ["true", "false"],
      default: "true",
    });
    const address = new cdk.CfnParameter(this, "PublicAddress", {
      description: "A public address, such as elrio.example.com; empty for the Session Manager tunnel only.",
      default: "",
    });
    const zoneId = new cdk.CfnParameter(this, "ZoneId", {
      description: "The Route 53 hosted zone the address is in (elrio cloud looks it up).",
      default: "",
    });
    const allowFrom = new cdk.CfnParameter(this, "AllowFrom", {
      type: "CommaDelimitedList",
      description: "The internet addresses (CIDR) that may reach the public address. 0.0.0.0/0 alone is anywhere: then AWS checks who is signed in first.",
      default: "",
    });
    const maxWorkers = new cdk.CfnParameter(this, "MaxWorkers", {
      type: "Number",
      description: "The most worker machines at once.",
      default: 4,
      minValue: 0,
    });
    const largestWorkerGb = new cdk.CfnParameter(this, "LargestWorkerGb", {
      type: "Number",
      description: "The largest worker machine that may start, by its memory in GB. A larger one starts only for a step that needs it, and costs more.",
      default: 128,
      allowedValues: SIZES.map((s) => String(s.memory_gb)),
    });
    const budgetUsd = new cdk.CfnParameter(this, "BudgetUsd", {
      type: "Number",
      description: "The monthly budget in US dollars: alerts at 50, 80 and 100%.",
      default: 50,
      minValue: 1,
    });
    const publicData = new cdk.CfnParameter(this, "PublicDataBuckets", {
      type: "CommaDelimitedList",
      description: "Public buckets machines may read inputs from.",
      default: "ngi-igenomes",
    });
    // A name and nothing else: a * would open every bucket of the account.
    const dataBuckets = new cdk.CfnParameter(this, "DataBuckets", {
      description: "The team's own buckets machines may read inputs from, in the elrio-install-role stack's DataBuckets too.",
      default: "",
      allowedPattern: BUCKETS,
      maxLength: 255,
    });
    const running = new cdk.CfnParameter(this, "Running", {
      description: "false after elrio cloud down: the machines are gone, the data stays.",
      allowedValues: ["true", "false"],
      default: "true",
    });
    const zones = new cdk.CfnParameter(this, "Zones", {
      type: "CommaDelimitedList",
      description: "The two zones the network is in, if it already names them (elrio cloud upgrade finds them); otherwise the region's first two.",
      default: "",
    });
    const hasZones = new cdk.CfnCondition(this, "HasZones", {
      expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(cdk.Fn.join(",", zones.valueAsList), "")),
    });
    const hasAddress = new cdk.CfnCondition(this, "HasAddress", {
      expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(address.valueAsString, "")),
    });
    // Open to every address: then AWS itself asks for a sign-in, with an
    // authenticator app, before anything reaches elrio (ARCHITECTURE.md §19).
    // `elrio cloud` refuses lists that come near it but don't say it.
    const anywhere = new cdk.CfnCondition(this, "Anywhere", {
      expression: cdk.Fn.conditionEquals(cdk.Fn.join(",", allowFrom.valueAsList), ANYWHERE),
    });
    const loginsOn = new cdk.CfnCondition(this, "WithLogins", {
      expression: cdk.Fn.conditionEquals(logins.valueAsString, "true"),
    });
    const hasDataBuckets = new cdk.CfnCondition(this, "HasDataBuckets", {
      expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(dataBuckets.valueAsString, "")),
    });
    const isRunning = new cdk.CfnCondition(this, "IsRunning", {
      expression: cdk.Fn.conditionEquals(running.valueAsString, "true"),
    });
    const serving = new cdk.CfnCondition(this, "Serving", {
      expression: cdk.Fn.conditionAnd(hasAddress, isRunning),
    });
    new cdk.CfnRule(this, "AddressNeedsLogins", {
      ruleCondition: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(address.valueAsString, "")),
      assertions: [
        {
          assert: cdk.Fn.conditionEquals(logins.valueAsString, "true"),
          assertDescription: "A public address needs logins: set RequireLogins to true.",
        },
        {
          assert: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(zoneId.valueAsString, "")),
          assertDescription: "A public address needs the Route 53 hosted zone it is in: set ZoneId.",
        },
      ],
    });
    // Which projects may use them is decided from who is signed in.
    new cdk.CfnRule(this, "DataBucketsNeedLogins", {
      ruleCondition: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(dataBuckets.valueAsString, "")),
      assertions: [
        {
          assert: cdk.Fn.conditionEquals(logins.valueAsString, "true"),
          assertDescription: "Your own buckets need logins: set RequireLogins to true.",
        },
      ],
    });
    const ifAddress = (yes: string, no: string): string =>
      cdk.Fn.conditionIf(hasAddress.logicalId, yes, no).toString();

    // Every role the setup makes is bounded by elrio-boundary, which the
    // person who made the elrio-install role made with it, so nothing here
    // can make an admin (deploy/aws/install-role.json).
    iam.PermissionsBoundary.of(this).apply(
      iam.ManagedPolicy.fromManagedPolicyName(this, "Boundary", BOUNDARY),
    );

    const region = cdk.Aws.REGION;
    const account = cdk.Aws.ACCOUNT_ID;
    const stackName = cdk.Aws.STACK_NAME;

    // Public subnets only: machines get public IPs for egress (image pulls)
    // instead of a NAT gateway; S3 traffic stays on the free gateway endpoint.
    const vpc = new ec2.Vpc(this, "Vpc", {
      maxAzs: 2,
      natGateways: 0,
      subnetConfiguration: [{ name: "public", subnetType: ec2.SubnetType.PUBLIC }],
      gatewayEndpoints: { S3: { service: ec2.GatewayVpcEndpointAwsService.S3 } },
    });

    // The subnets' zones: an install that already names its zones keeps
    // them, which AWS can see before changing anything; "the region's first
    // zone" it cannot, and would replace the subnets with the database in.
    const zone = (i: number) =>
      cdk.Fn.select(i, cdk.Token.asList(cdk.Fn.conditionIf(hasZones.logicalId, zones.valueAsList, cdk.Fn.getAzs())));
    vpc.publicSubnets.forEach((subnet, i) =>
      (subnet.node.defaultChild as ec2.CfnSubnet).addPropertyOverride("AvailabilityZone", zone(i)),
    );

    const store = new s3.Bucket(this, "Store", {
      blockPublicAccess: s3.BlockPublicAccess.BLOCK_ALL,
      encryption: s3.BucketEncryption.S3_MANAGED,
      enforceSSL: true,
      // The install's data: never deleted with the setup
      // (ARCHITECTURE.md §14.7).
      removalPolicy: cdk.RemovalPolicy.RETAIN,
      // A deleted or replaced file stays as an old copy, which can be got
      // back (docs/look-after-aws.md, "Get a deleted file back").
      versioned: true,
      lifecycleRules: [
        {
          abortIncompleteMultipartUploadAfter: cdk.Duration.days(1),
          noncurrentVersionExpiration: cdk.Duration.days(OLD_COPIES_DAYS),
          // The mark S3 leaves for a deleted file, once its old copies are gone.
          expiredObjectDeleteMarker: true,
        },
        {
          // Where two rules overlap, S3 follows the shorter one.
          tagFilters: { elrio: "cleaned-up" },
          noncurrentVersionExpiration: cdk.Duration.days(CLEANED_UP_DAYS),
        },
      ],
    });

    const machineSg = new ec2.SecurityGroup(this, "MachineSg", {
      vpc,
      description: "elrio workers and orchestrator (no inbound)",
      allowAllOutbound: true,
    });
    const dbSg = new ec2.SecurityGroup(this, "DbSg", { vpc, description: "elrio Postgres", allowAllOutbound: false });
    dbSg.addIngressRule(machineSg, ec2.Port.tcp(5432), "elrio machines");

    const db = new rds.DatabaseInstance(this, "Db", {
      engine: rds.DatabaseInstanceEngine.postgres({ version: rds.PostgresEngineVersion.VER_17 }),
      instanceType: ec2.InstanceType.of(ec2.InstanceClass.T4G, ec2.InstanceSize.MICRO),
      vpc,
      vpcSubnets: { subnetType: ec2.SubnetType.PUBLIC },
      publiclyAccessible: false,
      securityGroups: [dbSg],
      credentials: rds.Credentials.fromGeneratedSecret("elrio"),
      databaseName: "elrio",
      allocatedStorage: 20,
      storageType: rds.StorageType.GP3,
      storageEncrypted: true,
      multiAz: false,
      // Every run's history: kept with the setup gone, backed up daily. At
      // 20 GB the backups cost nothing (ARCHITECTURE.md §14.7).
      backupRetention: cdk.Duration.days(7),
      // AWS refuses to delete it, for anyone, until this is switched off.
      deletionProtection: true,
      removalPolicy: cdk.RemovalPolicy.RETAIN,
    });
    // Its password, kept with it. `db.secret` is the attachment; the secret
    // itself is the database's child.
    (db.node.findChild("Secret") as cdk.Resource).applyRemovalPolicy(cdk.RemovalPolicy.RETAIN);

    const role = new iam.Role(this, "MachineRole", {
      // Named, so that the elrio-install role may pass it to machines and
      // no other role (install-role.json). Roles are global: the region
      // keeps installs in two regions apart.
      roleName: `elrio-machine-${stackName}-${region}`,
      assumedBy: new iam.ServicePrincipal("ec2.amazonaws.com"),
      managedPolicies: [iam.ManagedPolicy.fromAwsManagedPolicyName("AmazonSSMManagedInstanceCore")],
    });
    // Trusted team (ARCHITECTURE.md §14.6): machines read and write the store.
    store.grantReadWrite(role);
    // They may delete a file, which leaves an old copy, but never that copy:
    // grantReadWrite allows s3:DeleteObject*. Nor may they tag that copy,
    // because the tag of a cleanup ends it sooner.
    role.addToPolicy(
      new iam.PolicyStatement({
        effect: iam.Effect.DENY,
        actions: ["s3:DeleteObjectVersion", "s3:PutObjectVersionTagging"],
        resources: [store.arnForObjects("*")],
      }),
    );
    db.secret!.grantRead(role);
    role.addToPolicy(
      new iam.PolicyStatement({
        actions: ["ssm:GetParameter"],
        resources: [`arn:aws:ssm:${region}:${account}:parameter/elrio/${stackName}/*`],
      }),
    );
    // The orchestrator launches workers (spot instant fleets from the worker
    // launch template) and can terminate them; only machines tagged
    // project=elrio. Workers end themselves by shutting down.
    role.addToPolicy(
      new iam.PolicyStatement({
        actions: ["ec2:CreateFleet", "ec2:RunInstances", "ec2:CreateTags", "ec2:DescribeInstances",
          "ec2:DescribeLaunchTemplates", "ec2:DescribeLaunchTemplateVersions", "ec2:DescribeSubnets",
          "ec2:DescribeInstanceTypeOfferings"],
        resources: ["*"],
      }),
    );
    role.addToPolicy(
      new iam.PolicyStatement({
        actions: ["ec2:TerminateInstances"],
        resources: ["*"],
        conditions: { StringEquals: { "ec2:ResourceTag/project": "elrio" } },
      }),
    );
    role.addToPolicy(new iam.PolicyStatement({ actions: ["iam:PassRole"], resources: [role.roleArn] }));
    // Spot requests need EC2's service-linked role, created on first use.
    role.addToPolicy(
      new iam.PolicyStatement({
        actions: ["iam:CreateServiceLinkedRole"],
        resources: ["*"],
        conditions: { StringEquals: { "iam:AWSServiceName": "spot.amazonaws.com" } },
      }),
    );
    // The read-only deploy key for the private pipelines repository, which
    // `elrio serve` uses to fetch new catalogue versions (ARCHITECTURE.md
    // §17). Whoever installs elrio creates the secret; until the web server
    // has its own machine and role, every machine with this role can read it.
    role.addToPolicy(
      new iam.PolicyStatement({
        actions: ["secretsmanager:GetSecretValue"],
        resources: [`arn:aws:secretsmanager:${region}:${account}:secret:elrio/pipelines-deploy-key-*`],
      }),
    );
    // Public buckets for inputs: each name in the list, as a bucket and as
    // its files.
    const arnsOf = (names: string[], suffix: string) =>
      cdk.Fn.split(",", cdk.Fn.join("", ["arn:aws:s3:::", cdk.Fn.join(`${suffix},arn:aws:s3:::`, names), suffix]));
    const arns = (suffix: string) => arnsOf(publicData.valueAsList, suffix);
    role.addToPolicy(
      new iam.PolicyStatement({ actions: ["s3:ListBucket", "s3:GetBucketLocation"], resources: arns("") }),
    );
    role.addToPolicy(new iam.PolicyStatement({ actions: ["s3:GetObject", "s3:GetObjectVersion"], resources: arns("/*") }));
    // The team's own buckets, read and never written. elrio-boundary must
    // name them too (install-role.json), which only an AWS admin changes.
    const own = cdk.Fn.split(",", dataBuckets.valueAsString);
    onlyIf(
      new iam.Policy(this, "DataBucketsPolicy", {
        roles: [role],
        statements: [
          new iam.PolicyStatement({ actions: ["s3:ListBucket", "s3:GetBucketLocation"], resources: arnsOf(own, "") }),
          new iam.PolicyStatement({ actions: ["s3:GetObject", "s3:GetObjectVersion"], resources: arnsOf(own, "/*") }),
        ],
      }),
      hasDataBuckets,
    );

    // Logins (ARCHITECTURE.md §19): a Cognito sign-in service in this
    // account. elrio keeps no passwords; Cognito does, and emails invites.
    const users = new cognito.UserPool(this, "Users", {
      signInAliases: { email: true },
      selfSignUpEnabled: false,
      autoVerify: { email: true },
      standardAttributes: { email: { required: true, mutable: true } },
      accountRecovery: cognito.AccountRecovery.EMAIL_ONLY,
      userInvitation: {
        emailSubject: "Your elrio login",
        emailBody:
          "You have been added to elrio. Sign in with {username} and the first password {####}, then choose your own.",
      },
      // The people's accounts are kept with the setup gone.
      removalPolicy: cdk.RemovalPolicy.RETAIN,
    });
    // An authenticator app for everyone, while every address may try a
    // password. Changed in place: the accounts stay.
    const accounts = users.node.defaultChild as cognito.CfnUserPool;
    accounts.addPropertyOverride("MfaConfiguration", cdk.Fn.conditionIf(anywhere.logicalId, "ON", "OFF"));
    accounts.addPropertyOverride("EnabledMfas", cdk.Fn.conditionIf(anywhere.logicalId, ["SOFTWARE_TOKEN_MFA"], cdk.Aws.NO_VALUE));
    const signInDomain = users.addDomain("Domain", {
      cognitoDomain: { domainPrefix: `elrio-${account}` },
    });
    // The tunnel's address (scripts/ui.sh), and the public one if there is one.
    const tunnel = "http://localhost:8080";
    const site = `https://${address.valueAsString}`;
    const theAddress = ifAddress(site, tunnel);
    const signInClient = users.addClient("SignIn", {
      generateSecret: false,
      preventUserExistenceErrors: true,
      supportedIdentityProviders: [cognito.UserPoolClientIdentityProvider.COGNITO],
      oAuth: {
        flows: { authorizationCodeGrant: true },
        scopes: [cognito.OAuthScope.OPENID, cognito.OAuthScope.EMAIL, cognito.OAuthScope.PROFILE],
        callbackUrls: cdk.Token.asList(
          cdk.Fn.conditionIf(hasAddress.logicalId, [`${site}/sign-in/done`, `${tunnel}/sign-in/done`], [`${tunnel}/sign-in/done`]),
        ),
        logoutUrls: cdk.Token.asList(cdk.Fn.conditionIf(hasAddress.logicalId, [`${site}/`, `${tunnel}/`], [`${tunnel}/`])),
      },
    });
    // The load balancer's own client, and the command line's, for an install
    // open to anywhere. There with or without that, because the
    // elrio-install role may not delete a client.
    const loadBalancerClient = users.addClient("LoadBalancer", {
      generateSecret: true,
      preventUserExistenceErrors: true,
      supportedIdentityProviders: [cognito.UserPoolClientIdentityProvider.COGNITO],
      oAuth: {
        flows: { authorizationCodeGrant: true },
        scopes: [cognito.OAuthScope.OPENID],
        callbackUrls: [`${theAddress}/oauth2/idpresponse`],
      },
      // Someone removed is out once this ends: the load balancer then asks again.
      accessTokenValidity: cdk.Duration.minutes(15),
    });
    const commandLineClient = users.addClient("CommandLine", {
      generateSecret: false,
      preventUserExistenceErrors: true,
      supportedIdentityProviders: [cognito.UserPoolClientIdentityProvider.COGNITO],
      oAuth: {
        flows: { authorizationCodeGrant: true },
        scopes: [cognito.OAuthScope.OPENID],
        // Cognito accepts any port of this computer's own address.
        callbackUrls: ["http://127.0.0.1/signed-in"],
      },
      accessTokenValidity: cdk.Duration.minutes(15),
      refreshTokenValidity: cdk.Duration.days(30),
    });
    new cognito.CfnUserPoolUser(this, "FirstAdmin", {
      userPoolId: users.userPoolId,
      username: adminEmail.valueAsString,
      desiredDeliveryMediums: ["EMAIL"],
      userAttributes: [
        { name: "email", value: adminEmail.valueAsString },
        { name: "email_verified", value: "true" },
      ],
    });
    // Adding a person on the People page makes their Cognito account;
    // removing them switches it off.
    role.addToPolicy(
      new iam.PolicyStatement({
        actions: ["cognito-idp:AdminCreateUser", "cognito-idp:AdminDisableUser"],
        resources: [users.userPoolArn],
      }),
    );

    const issuer = `https://cognito-idp.${region}.amazonaws.com/${users.userPoolId}`;
    // elrio serve's sign-in settings, used while logins are on
    // (scripts/elrio-settings.sh adds the address).
    const signIn = `--sign-in ${issuer} --sign-in-client ${signInClient.userPoolClientId} --cognito-user-pool ${users.userPoolId}`;
    // A worker older than this takes no more steps, and ends once the ones
    // it runs are done, or at once if it is stuck
    // (scripts/elrio-worker-age.sh).
    const MAX_AGE_HOURS = 24;
    // A worker older than this is ended whatever it runs
    // (ARCHITECTURE.md §20.3).
    const MAX_BUSY_HOURS = 72;
    // The install's current elrio version, which `elrio cloud up` and
    // `upgrade` set (ARCHITECTURE.md §14.7). Not a resource of the
    // stack, so that a change to the setup never sets it back.
    const versionParameter = `/elrio/${stackName}/version`;
    // Each machine runs one version: a worker the one it is tagged with by
    // the pool, the server machine the install's current one. That version
    // is loaded from the bucket's releases/, where `elrio cloud` copies it.
    const loadVersion = (file: string, dest: string): string[] => [
      `aws s3 cp --region ${region} "s3://${store.bucketName}/releases/$VERSION/${file}" ${dest}`,
      `chmod 0755 ${dest}`,
    ];
    const common = (): string[] => [
      "set -euxo pipefail",
      "dnf install -y docker python3 git",
      "systemctl enable --now docker",
      "mkdir -p /etc/elrio /var/lib/elrio",
      'IMDS=$(curl -sX PUT http://169.254.169.254/latest/api/token -H "X-aws-ec2-metadata-token-ttl-seconds: 300")',
      'VERSION=$(curl -sf -H "X-aws-ec2-metadata-token: $IMDS" http://169.254.169.254/latest/meta-data/tags/instance/elrio-version || true)',
      `[ -n "$VERSION" ] || VERSION=$(aws ssm get-parameter --region ${region} --name ${versionParameter} --query Parameter.Value --output text)`,
      ...loadVersion("elrio", "/usr/local/bin/elrio"),
      "curl -fsSL -o /etc/elrio/rds-ca.pem https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem",
      // No tracing while the secret is in variables: cloud-init's log (and
      // the EC2 console output) would otherwise contain the password.
      "set +x",
      `SECRET=$(aws secretsmanager get-secret-value --region ${region} --secret-id ${db.secret!.secretArn} --query SecretString --output text)`,
      // URL-encode the generated password.
      `DB_URL=$(SECRET="$SECRET" python3 -c 'import json,os,urllib.parse as u; s=json.loads(os.environ["SECRET"]); print("postgres://%s:%s@%s:%s/%s?sslmode=require&sslrootcert=/etc/elrio/rds-ca.pem" % (u.quote(s["username"],safe=""), u.quote(s["password"],safe=""), s["host"], s["port"], s.get("dbname","elrio")))')`,
      'TOKEN=$(curl -sX PUT http://169.254.169.254/latest/api/token -H "X-aws-ec2-metadata-token-ttl-seconds: 300")',
      'INSTANCE_ID=$(curl -sH "X-aws-ec2-metadata-token: $TOKEN" http://169.254.169.254/latest/meta-data/instance-id)',
      // Memory workers fill with jobs' requests: 90% of the machine's.
      "MEM_GB=$(awk '/MemTotal/ {printf \"%.1f\", $2 * 1024 / 1e9 * 0.9}' /proc/meminfo)",
      "umask 077",
      // Values are single-quoted: the URL contains '&', and this file is read
      // both by systemd (EnvironmentFile strips the quotes) and by bash.
      "cat > /etc/elrio/env <<ENV",
      "ELRIO_DB='$DB_URL'",
      `ELRIO_CAS='s3://${store.bucketName}/cas'`,
      "ELRIO_STORE='/var/lib/elrio'",
      `AWS_REGION='${region}'`,
      "INSTANCE_ID='$INSTANCE_ID'",
      "ELRIO_MEMORY_GB='$MEM_GB'",
      "ENV",
      "umask 022",
      "unset SECRET DB_URL TOKEN",
      "set -x",
      // `elrio-env <cmd>` runs a command with that environment (root only).
      "printf '#!/bin/bash\\nset -a; . /etc/elrio/env; set +a\\nexec \"$@\"\\n' > /usr/local/bin/elrio-env",
      "chmod 0755 /usr/local/bin/elrio-env",
    ];

    // Workers: `elrio worker` under systemd. When it exits (idle for 15 min, or
    // SIGTERM on spot interruption after finishing what it can), the machine
    // removes itself and decrements the desired capacity, so the pool falls
    // back to zero on its own.
    const workerData = ec2.UserData.forLinux();
    workerData.addCommands(
      ...common(),
      // Its size, as the pool tagged it: both must count the same memory, or
      // a step could wait for a machine that never takes it. Without the tag
      // it keeps to what it measured.
      'size() { curl -sf -H "X-aws-ec2-metadata-token: $IMDS" "http://169.254.169.254/latest/meta-data/tags/instance/$1" || true; }',
      "STEPS_MB=$(size elrio-steps-memory-mb)",
      "SMALLER=$(size elrio-smaller-size)",
      `[ -z "$STEPS_MB" ] || echo "ELRIO_MEMORY_GB='$((STEPS_MB / 1000)).$(printf %03d $((STEPS_MB % 1000)))'" >> /etc/elrio/env`,
      `[ -z "$SMALLER" ] || echo "ELRIO_SMALLER_SIZE='--smaller-size $SMALLER'" >> /etc/elrio/env`,
      // A worker ends itself: its launch template turns shutdown into
      // termination. The backstop for one that hangs instead of idling out.
      `shutdown -h +${MAX_BUSY_HOURS * 60}`,
      "cat > /usr/local/bin/elrio-worker-age <<'EOS'",
      script("elrio-worker-age.sh"),
      "EOS",
      "chmod 0755 /usr/local/bin/elrio-worker-age",
      "cat > /etc/systemd/system/elrio-worker-age.service <<'EOS'",
      "[Unit]",
      "Description=lets a worker machine a day old finish its steps, then ends it",
      "[Service]",
      "Type=oneshot",
      "EnvironmentFile=/etc/elrio/env",
      "ExecStart=/usr/local/bin/elrio-worker-age",
      "EOS",
      "cat > /etc/systemd/system/elrio-worker-age.timer <<'EOS'",
      "[Timer]",
      `OnBootSec=${MAX_AGE_HOURS}h`,
      "OnUnitActiveSec=10min",
      "[Install]",
      "WantedBy=timers.target",
      "EOS",
      "cat > /etc/systemd/system/elrio-worker.service <<'EOS'",
      "[Unit]",
      "Description=elrio worker",
      "After=docker.service network-online.target",
      "Requires=docker.service",
      "[Service]",
      "EnvironmentFile=/etc/elrio/env",
      // Fills its CPUs and memory with what jobs request.
      "ExecStart=/usr/local/bin/elrio worker --id ${INSTANCE_ID} --memory-gb ${ELRIO_MEMORY_GB} --only-what-fits $ELRIO_SMALLER_SIZE --lease 120 --idle-exit 900 --cloud aws",
      "ExecStopPost=/usr/sbin/shutdown -h now",
      "Restart=no",
      "TimeoutStopSec=3600",
      "[Install]",
      "WantedBy=multi-user.target",
      "EOS",
      "systemctl daemon-reload",
      "systemctl enable --now elrio-worker-age.timer",
      "systemctl enable --now elrio-worker",
    );

    const workerTemplate = new ec2.LaunchTemplate(this, "WorkerTemplate", {
      machineImage: ec2.MachineImage.latestAmazonLinux2023({ cpuType: ec2.AmazonLinuxCpuType.X86_64 }),
      role,
      securityGroup: machineSg,
      userData: workerData,
      requireImdsv2: true,
      httpPutResponseHopLimit: METADATA_HOPS,
      // So a worker can read the version the pool tagged it with.
      instanceMetadataTags: true,
      associatePublicIpAddress: true,
      instanceInitiatedShutdownBehavior: ec2.InstanceInitiatedShutdownBehavior.TERMINATE,
      blockDevices: [
        {
          deviceName: "/dev/xvda",
          volume: ec2.BlockDeviceVolume.ebs(200, { volumeType: ec2.EbsDeviceVolumeType.GP3, encrypted: true }),
        },
      ],
    });
    onlyIf(workerTemplate, isRunning);

    // Workers are plain EC2 machines launched by the orchestrator's scale hook
    // (elrio pool) with spot "instant fleets": no Auto Scaling
    // group, so nothing but spot reclamation ever ends a busy worker.
    const pool = {
      pool: "elrio",
      region,
      launch_template_id: workerTemplate.launchTemplateId!,
      subnets: vpc.publicSubnets.map((s) => s.subnetId),
      sizes: SIZES,
      max_age_hours: MAX_AGE_HOURS,
      max_busy_hours: MAX_BUSY_HOURS,
    };
    // The orchestrator: runs `elrio run --workers`, which launches workers
    // through `elrio-pool scale` while tasks wait (workers mirror the sources and
    // run the tasks; each ends itself when idle). In the cloud so it is close
    // to the database and store. Reached with Session Manager; stop it when unused.
    //
    // Its start-up script runs once, so it holds nothing that a setting
    // changes: those are the machine's tags, which AWS changes while it runs,
    // and elrio-settings reads them (scripts/elrio-settings.sh). AWS would
    // stop and start the machine for a changed script, ending its runs.
    const orchData = ec2.UserData.forLinux();
    orchData.addCommands(
      // cfn-signal, which says how the script ended (below).
      "dnf install -y aws-cfn-bootstrap",
      ...common(),
      ...loadVersion("elrio-pool", "/usr/local/bin/elrio-pool"),
      // What elrio-settings writes pool.json and serve.env from, beside the
      // settings in the machine's tags.
      "cat > /etc/elrio/pool.base.json <<'EOS'",
      cdk.Fn.toJsonString(pool),
      "EOS",
      `echo '${signIn}' > /etc/elrio/sign-in`,
      "cat > /usr/local/bin/elrio-settings <<'EOS'",
      script("elrio-settings.sh"),
      "EOS",
      "chmod 0755 /usr/local/bin/elrio-settings",
      "/usr/local/bin/elrio-settings",
      // Read by `elrio run --workers`.
      "echo \"ELRIO_SCALE_CMD='/usr/local/bin/elrio-pool scale'\" >> /etc/elrio/env",
      // The first admin, once: a later server machine finds an admin there,
      // and adds nobody, even if the first one was removed since.
      'ADMIN_EMAIL=$(/usr/local/bin/elrio-settings tag elrio-admin-email)',
      'ADMIN_NAME=$(/usr/local/bin/elrio-settings tag elrio-admin-name)',
      '/usr/local/bin/elrio-env /usr/local/bin/elrio accounts add "$ADMIN_EMAIL" --name "$ADMIN_NAME" --role admin --if-no-admin',
      // The user interface, on this machine only (scripts/ui.sh opens it).
      "cat > /etc/systemd/system/elrio-serve.service <<'EOS'",
      script("elrio-serve.service"),
      "EOS",
      "systemctl daemon-reload",
      "systemctl enable --now elrio-serve",
      // The machine is ready once elrio serve answers on it; if it does not
      // within 10 minutes, the last try fails the script.
      "for i in $(seq 120); do curl -sf -o /dev/null http://127.0.0.1:8080/ && break; sleep 5; done",
      "curl -sf -o /dev/null http://127.0.0.1:8080/",
    );
    const orchestrator = new ec2.Instance(this, "Orchestrator", {
      vpc,
      vpcSubnets: { subnetType: ec2.SubnetType.PUBLIC },
      instanceType: new ec2.InstanceType("t3.small"),
      machineImage: ec2.MachineImage.latestAmazonLinux2023({ cpuType: ec2.AmazonLinuxCpuType.X86_64 }),
      role,
      securityGroup: machineSg,
      userData: orchData,
      // User data only runs on first boot, so a change needs a new machine.
      // It holds nothing that is not in the database or the store.
      userDataCausesReplacement: true,
      httpTokens: ec2.HttpTokens.REQUIRED,
      httpPutResponseHopLimit: METADATA_HOPS,
      // So it can read its settings.
      instanceMetadataTags: true,
      associatePublicIpAddress: true,
      blockDevices: [
        {
          deviceName: "/dev/xvda",
          volume: ec2.BlockDeviceVolume.ebs(200, { volumeType: ec2.EbsDeviceVolumeType.GP3, encrypted: true }),
        },
      ],
    });
    // AWS counts the machine as made only once it says that elrio answers on
    // it, and only then removes the one it replaces. If the script fails, or
    // says nothing in time, AWS puts the old setup back, with the old machine
    // still there.
    const server = orchestrator.node.defaultChild as ec2.CfnInstance;
    server.cfnOptions.creationPolicy = { resourceSignal: { count: 1, timeout: "PT20M" } };
    orchData.addOnExitCommands(
      `/opt/aws/bin/cfn-signal --stack ${stackName} --resource ${server.logicalId} --region ${region} -e $exitCode`,
    );
    // The settings, and leave to read them on the machine.
    const tags = cdk.Tags.of(server);
    tags.add("elrio-max-workers", maxWorkers.valueAsString);
    tags.add("elrio-largest-worker-gb", largestWorkerGb.valueAsString);
    tags.add("elrio-logins", logins.valueAsString);
    tags.add("elrio-address", ifAddress(address.valueAsString, "none"));
    tags.add("elrio-sign-in-front", cdk.Fn.conditionIf(anywhere.logicalId, commandLineClient.userPoolClientId, "none").toString());
    // With spaces: a tag may not hold a comma everywhere.
    tags.add("elrio-data-buckets", cdk.Fn.conditionIf(hasDataBuckets.logicalId, cdk.Fn.join(" ", own), "none").toString());
    tags.add("elrio-admin-email", adminEmail.valueAsString);
    tags.add("elrio-admin-name", adminName.valueAsString);
    // In the first subnet's zone, said the same way as the subnet's.
    server.addPropertyOverride("AvailabilityZone", zone(0));
    orchestrator.node.addDependency(db);
    onlyIf(orchestrator, isRunning);

    this.publicAddress(vpc, orchestrator, {
      address: address.valueAsString,
      zoneId: zoneId.valueAsString,
      allowFrom,
      hasAddress,
      serving,
      anywhere,
      users,
      issuer,
      domain: signInDomain.domainName,
      loadBalancerClient: loadBalancerClient.userPoolClientId,
      commandLineClient: commandLineClient.userPoolClientId,
    });

    // Account-wide budget alerts.
    new budgets.CfnBudget(this, "Budget", {
      budget: {
        budgetName: "elrio",
        budgetType: "COST",
        timeUnit: "MONTHLY",
        budgetLimit: { amount: budgetUsd.valueAsNumber, unit: "USD" },
      },
      notificationsWithSubscribers: [
        ...[50, 80, 100].map((threshold) => ({ type: "ACTUAL", threshold })),
        { type: "FORECASTED", threshold: 100 },
      ].map(({ type, threshold }) => ({
        notification: {
          notificationType: type,
          comparisonOperator: "GREATER_THAN",
          threshold,
          thresholdType: "PERCENTAGE",
        },
        subscribers: [{ subscriptionType: "EMAIL", address: alertEmail.valueAsString }],
      })),
    });

    new cdk.CfnOutput(this, "CasUrl", { value: `s3://${store.bucketName}/cas` });
    new cdk.CfnOutput(this, "BucketName", { value: store.bucketName });
    new cdk.CfnOutput(this, "WorkerTemplateId", { value: workerTemplate.launchTemplateId!, condition: isRunning });
    new cdk.CfnOutput(this, "OrchestratorId", { value: orchestrator.instanceId, condition: isRunning });
    new cdk.CfnOutput(this, "VersionParameter", { value: versionParameter });
    new cdk.CfnOutput(this, "DbSecretArn", { value: db.secret!.secretArn });
    new cdk.CfnOutput(this, "UserPoolId", { value: users.userPoolId });
    new cdk.CfnOutput(this, "SignInIssuer", { value: issuer });
    new cdk.CfnOutput(this, "SignInClientId", { value: signInClient.userPoolClientId });
    new cdk.CfnOutput(this, "SignInDomain", { value: signInDomain.baseUrl() });
    new cdk.CfnOutput(this, "Logins", { value: cdk.Fn.conditionIf(loginsOn.logicalId, "on", "off").toString() });
    new cdk.CfnOutput(this, "Address", { value: theAddress });
  }

  /**
   * A load balancer with an Amazon certificate in front of the
   * orchestrator's elrio serve (ARCHITECTURE.md §19). Only
   * `allowFrom` reaches it, and only it reaches the orchestrator. When that
   * is anywhere, it passes on only requests of people who signed in. Its
   * security groups are there with or without an address, and cost
   * nothing; the rest only with one, and the load balancer only while the
   * install is running.
   */
  private publicAddress(
    vpc: ec2.IVpc,
    orchestrator: ec2.Instance,
    site: {
      address: string;
      zoneId: string;
      allowFrom: cdk.CfnParameter;
      hasAddress: cdk.CfnCondition;
      serving: cdk.CfnCondition;
      anywhere: cdk.CfnCondition;
      users: cognito.IUserPool;
      issuer: string;
      domain: string;
      loadBalancerClient: string;
      commandLineClient: string;
    },
  ): void {
    const zone = route53.HostedZone.fromHostedZoneId(this, "Zone", site.zoneId);
    const certificate = new acm.Certificate(this, "Certificate", {
      domainName: site.address,
      validation: acm.CertificateValidation.fromDns(zone),
    });
    onlyIf(certificate, site.hasAddress);
    const lbSg = new ec2.SecurityGroup(this, "AddressSg", {
      vpc,
      description: "elrio public address: the listed addresses only",
      allowAllOutbound: false,
    });
    // The load balancer checks sign-ins before a rule opens it to anywhere.
    // Said with Ref inside Fn::If and not with DependsOn: AWS documents that
    // what depends on a resource whose condition is false is not made either,
    // which with a list would be every rule.
    const after = (condition: string, id: string) => ({ "Fn::If": [condition, { Ref: id }, ""] });
    const checks = {
      Listener: cdk.Lazy.any({
        produce: () => after(site.serving.logicalId, cdk.Stack.of(this).getLogicalId(https.node.defaultChild as cdk.CfnElement)),
      }),
      Agents: after(CHECKING, "AgentsSignIn"),
      Api: after(CHECKING, "ApiSignIn"),
    };
    // One rule for each listed address, on each port: https, and http,
    // which only sends people to https.
    const rule = (port: number, description: string) => ({
      Type: "AWS::EC2::SecurityGroupIngress",
      Condition: site.hasAddress.logicalId,
      Metadata: { After: checks },
      Properties: {
        GroupId: { "Fn::GetAtt": [cdk.Stack.of(this).getLogicalId(lbSg.node.defaultChild as cdk.CfnElement), "GroupId"] },
        CidrIp: { Ref: "Cidr" },
        IpProtocol: "tcp",
        FromPort: port,
        ToPort: port,
        Description: description,
      },
    });
    new ForEach(this, "AllowFromRules", {
      // AWS refuses a loop named like anything else in the template.
      name: "AllowedAddresses",
      item: "Cidr",
      list: site.allowFrom.logicalId,
      resources: {
        "AddressHttps&{Cidr}": rule(443, "listed address"),
        "AddressHttp&{Cidr}": rule(80, "listed address, sent to https"),
      },
    });
    const lb = new elbv2.ApplicationLoadBalancer(this, "AddressLb", {
      vpc,
      vpcSubnets: { subnetType: ec2.SubnetType.PUBLIC },
      internetFacing: true,
      securityGroup: lbSg,
    });
    // The orchestrator's own group: elrio serve, from the load balancer only.
    const serveSg = new ec2.SecurityGroup(this, "ServeSg", {
      vpc,
      description: "elrio serve on the orchestrator, from the load balancer only",
      allowAllOutbound: false,
    });
    serveSg.addIngressRule(lbSg, ec2.Port.tcp(8080), "the load balancer");
    lbSg.addEgressRule(serveSg, ec2.Port.tcp(8080), "elrio serve");
    orchestrator.addSecurityGroup(serveSg);
    const https = lb.addListener("Https", {
      port: 443,
      protocol: elbv2.ApplicationProtocol.HTTPS,
      certificates: [certificate],
      sslPolicy: elbv2.SslPolicy.RECOMMENDED_TLS,
      open: false,
    });
    const serve = https.addTargets("Serve", {
      port: 8080,
      protocol: elbv2.ApplicationProtocol.HTTP,
      targets: [new targets.InstanceTarget(orchestrator, 8080)],
      // A new server machine takes over after two answers.
      healthCheck: {
        path: "/",
        healthyHttpCodes: "200",
        interval: cdk.Duration.seconds(10),
        healthyThresholdCount: 2,
      },
      // Live logs and the run page keep connections open.
      deregistrationDelay: cdk.Duration.seconds(10),
    });
    this.signInCheck(lbSg, https, serve, site);
    // Long-lived streams (live logs) outlast the default 60 s.
    lb.setAttribute("idle_timeout.timeout_seconds", "3600");
    lb.addListener("Http", {
      port: 80,
      open: false,
      defaultAction: elbv2.ListenerAction.redirect({ protocol: "HTTPS", port: "443", permanent: true }),
    });
    onlyIf(lb, site.serving);
    const record = new route53.ARecord(this, "AddressRecord", {
      zone,
      // Ends in a dot: the zone's name is not known here.
      recordName: `${site.address}.`,
      target: route53.RecordTarget.fromAlias(new route53targets.LoadBalancerTarget(lb)),
    });
    onlyIf(record, site.serving);
  }

  /**
   * For an install open to anywhere: the load balancer passes a request on
   * only if Cognito vouches for who sent it (ARCHITECTURE.md §19). A browser
   * signs in and gets a cookie. The command line and agents send an access
   * token of their own client, since they have no browser. elrio then checks
   * its own login or key, as everywhere.
   */
  private signInCheck(
    lbSg: ec2.SecurityGroup,
    https: elbv2.ApplicationListener,
    serve: elbv2.ApplicationTargetGroup,
    site: {
      serving: cdk.CfnCondition;
      anywhere: cdk.CfnCondition;
      users: cognito.IUserPool;
      issuer: string;
      domain: string;
      loadBalancerClient: string;
      commandLineClient: string;
    },
  ): void {
    const checking = new cdk.CfnCondition(this, CHECKING, {
      expression: cdk.Fn.conditionAnd(site.serving, site.anywhere),
    });
    const forward = { Type: "forward", Order: 2, TargetGroupArn: serve.targetGroupArn };
    const cognitoCheck = (signedOut: "authenticate" | "deny") => ({
      Type: "authenticate-cognito",
      Order: 1,
      AuthenticateCognitoConfig: {
        UserPoolArn: site.users.userPoolArn,
        UserPoolClientId: site.loadBalancerClient,
        UserPoolDomain: site.domain,
        Scope: "openid",
        OnUnauthenticatedRequest: signedOut,
      },
    });
    const claim = (name: string, value: string) => ({ Name: name, Format: "single-string", Values: [value] });
    const rule = (id: string, priority: number, condition: object, check: object) => {
      const made = new cdk.CfnResource(this, id, {
        type: "AWS::ElasticLoadBalancingV2::ListenerRule",
        properties: { ListenerArn: https.listenerArn, Priority: priority, Conditions: [condition], Actions: [check, forward] },
      });
      made.overrideLogicalId(id);
      made.cfnOptions.condition = checking;
      return made;
    };
    const agents = rule(
      "AgentsSignIn",
      1,
      { Field: "http-header", HttpHeaderConfig: { HttpHeaderName: "Authorization", Values: ["Bearer *"] } },
      {
        Type: "jwt-validation",
        Order: 1,
        JwtValidationConfig: {
          Issuer: site.issuer,
          JwksEndpoint: `${site.issuer}/.well-known/jwks.json`,
          // An ID token, or one of another client, is not a key to the door.
          AdditionalClaims: [claim("token_use", "access"), claim("client_id", site.commandLineClient)],
        },
      },
    );
    // A page's own requests get a 401, which the web UI answers by signing in
    // again: a request can't follow a redirect to a sign-in page.
    const api = rule("ApiSignIn", 2, { Field: "path-pattern", PathPatternConfig: { Values: ["/api/*"] } }, cognitoCheck("deny"));
    const listener = https.node.defaultChild as elbv2.CfnListener;
    listener.addPropertyOverride(
      "DefaultActions",
      cdk.Fn.conditionIf(site.anywhere.logicalId, [cognitoCheck("authenticate"), forward], [{ Type: "forward", TargetGroupArn: serve.targetGroupArn }]),
    );
    // To Cognito, for its keys and tokens.
    const out = new ec2.CfnSecurityGroupEgress(this, "ToCognito", {
      groupId: lbSg.securityGroupId,
      cidrIp: ANYWHERE,
      ipProtocol: "tcp",
      fromPort: 443,
      toPort: 443,
      description: "Cognito, to check sign-ins",
    });
    out.cfnOptions.condition = checking;
    for (const r of [agents, api]) r.addDependency(out);
  }
}
