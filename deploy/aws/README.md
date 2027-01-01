# elrio on AWS

This page sets up elrio in your own AWS account, so that pipelines run on machines
there and your team shares one server. You run three commands from your laptop:

```sh
elrio cloud up        # set it up
elrio cloud upgrade   # move to a new version, or change a setting
elrio cloud down      # take the machines down, and keep the data
```

Each says what it is going to do and asks before it does it. `up` also says what it
costs.

Your data stays in your account. elrio's makers have no access to it.

## What you get, and what it costs

| | Cost |
|---|---|
| A small server machine, for the web pages and for starting runs | About $35 a month |
| A Postgres database, for the history and the queue | About $12 a month |
| An S3 bucket for all files | About $2.30 a month for each 100 GB |
| Worker machines with 8 CPUs and 32 GB, only while there is work | Nothing when idle |
| A web address, if you want one | About $18 to $25 a month |

Workers are spot machines, which AWS sells for much less and can take back at any time.
elrio starts them when steps are waiting, four at most unless you raise the limit, and
each ends itself after 15 minutes with nothing to do. AWS emails you when the month's
cost reaches 50, 80 and 100% of a budget you set.

A worker takes no new steps after 24 hours, and is ended after three days even if a step
is still running. Without a limit, a step that hangs would cost money until somebody
noticed. A step that needs more than two days or so may not finish.

## Set it up

You need elrio on your laptop, an AWS login that the AWS command line can use
(`AWS_PROFILE`), and someone with admin rights in the AWS account for the first step.

### The elrio-install role

elrio never gets admin rights. It works through one role, `elrio-install`, which an admin
makes once per account from [install-role.json](install-role.json). The file is short, so
your IT team can read it first.

```sh
curl -fsSLO https://raw.githubusercontent.com/elrio-io/elrio/main/deploy/aws/install-role.json
aws cloudformation deploy --stack-name elrio-install-role \
  --template-file install-role.json --capabilities CAPABILITY_NAMED_IAM
```

The role can set up and change elrio. It can't delete your files, your database or your
accounts, and it can't make anyone an admin. That way a bug in elrio, or a mistake by
whoever runs it, can't destroy your results.

Anyone in the account who is allowed to assume the role can use it. To name one user or
role, add `--parameter-overrides TrustedPrincipal=<their ARN>`.

### Start it

```sh
elrio cloud up --region us-east-1 \
  --alert-email alerts@example.com \
  --admin-email ada@example.com --admin-name "Ada Lovelace"
```

This takes about 20 minutes, most of it spent waiting for the database. The admin gets an
email from AWS with a first password.

| Setting | What it is | Unless you say otherwise |
|---|---|---|
| `--alert-email` | Who gets emails about the budget | You have to give it |
| `--admin-email`, `--admin-name` | The first admin | You have to give them |
| `--max-workers` | The most worker machines at once | 4 |
| `--budget-usd` | The monthly budget | 50 |
| `--address`, `--allow-from` | A web address, and who can reach it | None |
| `--public-data` | Public buckets that machines may read | `ngi-igenomes` |
| `--logins` | Whether people have to sign in | `true` |
| `--stack` | The install's name in AWS, starting with `elrio` | `Elrio` |

The settings are kept in AWS with the install. To change one later, give only that one:

```sh
elrio cloud upgrade --max-workers 8
```

If a new AWS account isn't allowed enough processors for one worker, the run's page says
so and tells you what to ask AWS for.

### A public address

Without an address, nothing can reach elrio from the internet, and you open it through a
tunnel (below). That is the safest way to start. For a team, an address such as
`https://elrio.example.com` is easier.

It needs a domain in Route 53 in the same account, and logins switched on. Make the
domain's zone once, and point your domain at the four name servers it prints:

```sh
aws route53 create-hosted-zone --name example.com --caller-reference example-2027
elrio cloud upgrade --address elrio.example.com --allow-from 203.0.113.7,198.51.100.0/24
```

Only the internet addresses in `--allow-from` can reach it. We ask you to list them
because elrio [hasn't had an independent security review](../../SECURITY.md) yet.

## Use it

Open the address and sign in. Then connect your own computer:

```sh
elrio login https://elrio.example.com
elrio pipelines add expression ./examples/expression --version 1.0
```

The second command adds a pipeline on your laptop. To add one to the server, put it in a
git repository, and use the Pipelines page or `--api`:

```sh
elrio pipelines add rnaseq github.com/your-lab/pipelines//rnaseq@rnaseq-v1.0 \
  --version 1.0 --api https://elrio.example.com
```

Next, [let people sign in](../../docs/sign-in.md), [share a
pipeline](../../docs/share-a-pipeline.md) with them, or [connect an AI
agent](../../docs/ai-agent.md).

### A private repository

The server needs a key to read a private repository. Make one that can only read:

```sh
ssh-keygen -t ed25519 -N '' -C elrio-pipelines -f pipelines-deploy-key
aws secretsmanager create-secret --name elrio/pipelines-deploy-key \
  --secret-string file://pipelines-deploy-key
```

Add `pipelines-deploy-key.pub` to the repository as a read-only deploy key, delete both
files, and restart elrio with `scripts/orch.sh 'systemctl restart elrio-serve'`. Then name
the pipeline as `git@github.com:your-lab/pipelines.git//rnaseq@rnaseq-v1.0`. Worker
machines can read this key too.

## Upgrade

```sh
elrio cloud upgrade
```

You have to be an admin of the install. It shows which version you are moving to, what
changes in AWS, and which runs are going, and then asks. Usually the pages are away for
about ten seconds.

Read the preview before you confirm. Each line gives the AWS resource type and its
name in the stack. `[+]` adds a resource, `[-]` removes one, `[~]` updates one and
`[!]` replaces one. If AWS hasn't settled whether an update will replace a resource,
look for `may replace`. For example, elrio waits for active runs to finish even if
replacing the server is only a possibility. New runs wait until the upgrade finishes.

When the bucket first starts keeping deleted and replaced files, elrio waits for
active runs to finish and holds new runs while S3 takes 15 minutes to enable
versioning. Later upgrades skip that wait if versioning is already enabled.

Check lines marked `[review access]` for changes to permissions or firewall rules.
The preview shows selected values such as ports, address ranges and security group IDs when AWS supplies
them. It hides scripts, policy documents and other potentially sensitive values.
A review flag alone doesn't tell you whether access will expand.

Runs that are going carry on, and finish on the version they started with. If a run
changed version halfway, you couldn't say which version made its results.

Sometimes an upgrade has to replace the server machine. It then waits for runs to finish
first, and AWS keeps the old machine until elrio answers on the new one. elrio refuses any
upgrade that would replace or delete the bucket, the database or the accounts.

If the server doesn't answer, elrio can't check that you are an admin, so it stops. Use
`elrio cloud upgrade --repair` to go by your rights in AWS instead.

## Take it down

`elrio cloud down` removes the machines and the web address's load balancer. The files,
the database and the accounts stay, and the database still costs about $12 a month.
`elrio cloud up` brings everything back as it was.

### Delete everything

elrio has no command for this, because a mistake couldn't be undone. Someone with admin
rights does it in the AWS console:

1. Run `elrio cloud down`.
2. In RDS, take a last snapshot of the database if you might want its history. Then
   choose **Modify**, switch off deletion protection, and delete the database. AWS
   refuses to delete it before that.
3. In CloudFormation, delete the stack `Elrio`.
4. Delete what is left, if you are sure: the S3 bucket (empty it first with **Empty**
   in the S3 console, which removes the old copies too), the user pool in
   Cognito, the database password in Secrets Manager, and the `elrio-install-role` stack.

`scripts/strays.sh` lists anything that is still there.

## Backups

The database keeps a backup for each of the last 7 days. AWS also refuses to delete the
database until someone switches off its deletion protection, so one wrong click can't
remove the history of every run.

Files in S3 aren't copied anywhere else. elrio doesn't change or delete your results, but
someone with rights to the bucket could. The bucket therefore keeps an old copy of every
file that is deleted or replaced, for 90 days. We chose 90 because a mistake with results
that nobody opens often can go unnoticed for weeks. AWS charges for an old copy like for
any other file: 1 TB deleted by mistake, or on purpose, costs about $23 a month until its
90 days are over. elrio's own machines can't delete old copies.

### Get a deleted file back

It takes someone with admin rights in the AWS account, because the `elrio-install` role
can't do it. When a file is deleted, S3 puts a mark on top of it, and removing the mark
brings the file back. This does so for every deleted file of one run, and for its logs:

```sh
BUCKET=<the install's bucket>
RUN=<run ID>
for prefix in "cas/runs/$RUN/" "cas/logs/$RUN/"; do
  aws s3api list-object-versions --bucket "$BUCKET" --prefix "$prefix" \
    --query 'DeleteMarkers[?IsLatest].[Key,VersionId]' --output text |
  while read -r key version; do
    [ "$key" = None ] && continue   # what aws prints when it finds none
    aws s3api delete-object --bucket "$BUCKET" --key "$key" --version-id "$version"
  done
done
```

The bucket's name is under **Outputs** in the CloudFormation console, as `BucketName`.
For everything that elrio keeps, use the one prefix `cas/`.

If a file was replaced, open it in the S3 console, choose **Versions**, and delete the
newest one. elrio checks each file's fingerprint when it reads it, so it won't take a
replaced file for the right one.

To delete something for good before the 90 days are over, such as a client's data, switch
on **Show versions** in the S3 console and delete every version of it.

## When you need to look inside

The scripts in `scripts/` are for whoever looks after the install. Clone this repository,
and copy `settings.example.env` to `settings.env` with your AWS profile, region and
install name.

```sh
scripts/ui.sh                             # open elrio at http://localhost:8080 through a tunnel
scripts/orch.sh 'elrio status'            # run a command on the server machine
scripts/workers.sh 2                      # start 2 workers by hand; 0 ends them all
scripts/strays.sh                         # list what AWS still has under elrio's name
python3 scripts/rotate-db-password.py     # give the database a new password
```

`ui.sh` needs the [Session Manager
plugin](https://docs.aws.amazon.com/systems-manager/latest/userguide/session-manager-working-with-install-plugin.html).

Change the password if someone may have seen it. The script needs admin rights, refuses to
start while a run is going, never shows the password, and can be run again if it stops
halfway.

## Change the setup itself

The setup is written with AWS CDK in `lib/`. The tests don't need an AWS account:

```sh
pnpm install
pnpm test
pnpm run template     # the template that each release carries
```

Two rules matter. The template has to stay under 51,200 bytes, because a larger one needs
a bucket to upload it to before there is one. And a resource's logical ID can't change,
because AWS would delete the old resource and make a new one. [ARCHITECTURE.md
§14](../../ARCHITECTURE.md) has the details.
