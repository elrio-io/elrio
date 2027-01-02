# Look after elrio on AWS

This page is for the admin of an elrio that was [set up on AWS](../deploy/aws/README.md). It
shows how to change a setting, upgrade, get a deleted file back, and take elrio down.

The `elrio cloud` commands show what they will do, and ask before they do it. The other
commands on this page start at once. If you gave `--region`
or `--stack` when you set elrio up, give them here too.

## Change a setting

Give only the setting that changes. For example, to allow eight worker machines at once:

```sh
elrio cloud upgrade --max-workers 8
```

This also moves elrio to the newest release. To stay on yours, add `--version` with its
number. [Every setting](../deploy/aws/README.md#every-setting) is in one table.

## Choose the largest worker machine

A step says in its pipeline how much [memory and how many
processors](software.md#give-a-step-more-memory-or-cpus) it needs. elrio starts the smallest of
these machines that has both, so that small steps stay on the cheapest one:

| Memory | Of which steps get | Processors | About, for each hour |
|---|---|---|---|
| 32 GB | 29 GB | 8 | $0.25 |
| 64 GB | 58 GB | 8 | $0.30 |
| 128 GB | 116 GB | 16 | $0.50 |
| 256 GB | 232 GB | 32 | $0.90 |

The prices are for spot machines in Ireland in January 2027, and they change. The rest of the
memory is for the machine's own system.

Machines of up to 128 GB may start, unless you choose another limit. To allow the largest one:

```sh
elrio cloud upgrade --largest-worker-gb 256
```

A step that needs more than the limit is refused before its run starts. The message names the
step and the limit it needs.

`--max-workers` counts machines of every size together. When all places are taken and a step
needs a larger machine, a smaller one finishes its steps, takes no new ones and makes room. If
that takes longer than an hour, another small one does the same. The large step can still wait
for hours if every machine runs long steps.

AWS limits how many processors an account may use at once. If yours allows too few for a large
machine, the run's page says so and what to ask AWS for.

## Get back in when your internet address changes

Only the internet addresses on your install's list can reach elrio. Your address can change
when you work somewhere else, or when your internet provider gives you a new one. elrio then
stops loading, and `elrio cloud upgrade` says `cannot reach`. From the new place, run:

```sh
elrio cloud allow
```

It finds the address you are at, shows the change, and asks before it makes it:

```
Change who can reach https://elrio.example.com (called Elrio in AWS, in eu-west-1):
  [+] Add     198.51.100.9/32  (you, now)
      Stays   203.0.113.7/32
  Nothing else changes, and runs carry on.
```

This needs a login to your AWS account that may use the `elrio-install` role, as `elrio cloud
upgrade` does. It doesn't ask elrio whether you are an admin, because elrio can't be reached.
Your version of elrio stays the same.

For a colleague whose address changed, give theirs. They can see it at
https://checkip.amazonaws.com.

```sh
elrio cloud allow 192.0.2.4
```

Take an address off the list when nobody uses it any more, because whoever has it next could
open your sign-in page:

```sh
elrio cloud allow --remove 203.0.113.7
```

## Let people sign in from anywhere

If people's addresses change often, you can drop the list. AWS then asks everyone for a
password and a code from an authenticator app before they reach elrio:

```sh
elrio cloud upgrade --allow-from anywhere
```

This also moves elrio to the newest release. Your network and your files stay as they are.
Afterwards, each person:

1. opens elrio and signs in. AWS shows a code to scan with an authenticator app, such as
   Google Authenticator or 1Password. AWS says that it may let a new person in without the
   app the first time, so make sure that only they can read their invite email,
2. runs `elrio login` again on each computer, and
   [for each AI agent](ai-agent.md#connect-it), because older logins no longer get in.

Programs that have only a key in `ELRIO_KEY` can't get in from then on. If you need them,
keep the list.

To go back to a list, give the addresses:

```sh
elrio cloud allow 203.0.113.7
```

Like any `elrio cloud allow`, this needs only your AWS login, so it also works if nobody can
sign in to elrio. AWS stops asking for the app some minutes before it closes the other
addresses. Until then, a password is enough from anywhere.

### If someone loses their authenticator app

elrio has no button for this yet. Someone with admin rights in the AWS account can reset it.
The `elrio-install` role isn't enough. In the CloudFormation console, open the install and copy
`UserPoolId` from its **Outputs**. Then run this with the person's email address:

```sh
aws cognito-idp admin-delete-software-token --region us-east-1 \
  --user-pool-id us-east-1_EXAMPLE --username ada@example.com
```

AWS asks them to set up an app again at their next sign-in. They keep their password, their
role and their projects.

## Upgrade

First [update elrio on your own computer](update.md), and read there whether the new release
needs anything from you. Then:

```sh
elrio cloud upgrade
```

elrio shows a preview like this one, and waits for your answer:

```
Upgrade https://elrio.example.com (called Elrio in AWS, in eu-west-1):
  elrio 0.3.0 → 0.4.0
  AWS resource changes (2)   [~] Update in place 2
    [~] Update in place  AWS::S3::Bucket  Store1D2A845B
        VersioningConfiguration  (values hidden or unavailable)
        LifecycleConfiguration  (values hidden or unavailable)
    [~] Update in place  AWS::RDS::DBInstance  Db5D02A0A9
        DeletionProtection  (values hidden or unavailable)
  Stays as it is: people's accounts and the network.
  The bucket starts keeping deleted and replaced files. AWS needs 15 minutes for
  that, this once, and runs started until the upgrade is done wait.
  The server machine stays; its pages are away for about 10 seconds.
  1 run is in progress (RNASEQ-14): the upgrade waits for it to finish first.
```

The last lines say what your team will notice. The lines that start with a sign are the
parts of the setup in AWS that change:

| Sign | Meaning |
|---|---|
| `[+]` | Adds it |
| `[-]` | Removes it |
| `[~]` | Changes it. `may replace` means that AWS decides during the upgrade whether to make a new one |
| `[!]` | Replaces it with a new one |
| `[review access]` | Permissions or firewall rules change. It can mean more access or less, so look at these |

elrio refuses an upgrade that would delete or replace your files, the database or people's
accounts.

Runs that are going usually carry on, and finish on the version they started with. The
upgrade waits for them only if the server machine may be replaced, or if the bucket has to
change as above. New runs then start when the upgrade is done.

### If you have no web address

[Open the tunnel](#open-elrio-without-a-web-address) first, sign in with
`elrio login http://localhost:8080`, and add `--api http://localhost:8080` to
`elrio cloud upgrade` and `elrio cloud down`.

If elrio prints `A new server machine is starting`, the tunnel to the old machine breaks. Start
`scripts/ui.sh` again while the upgrade waits. Otherwise the upgrade says after 20 minutes that
it failed, although it worked.

### If the server doesn't answer

elrio normally asks the server whether you are an admin. If the server is broken, use:

```sh
elrio cloud upgrade --repair
```

Your rights in AWS then decide. If you have no web address, add `--api http://localhost:8080`
here too.

## Get a deleted file back

S3 keeps every deleted or replaced file for 90 days. After that it is gone. The old files
cost as much as any others, about $23 a month for 1 TB. Files that [cleaning up a
run](free-space.md) deleted are kept for only 7 days, so that it saves money soon.

You need admin rights in the AWS account, because the `elrio-install` role can't do this. You
also need the run's long ID, which isn't its name `RNASEQ-14`. It is the `run_id` that [this
script](#scripts-for-looking-inside) prints for each run:

```sh
scripts/orch.sh 'elrio runs --json'
```

These commands bring back every deleted file of one run, and its logs:

```sh
BUCKET=<the install's bucket>
RUN=<the run's long ID>
for prefix in "cas/runs/$RUN/" "cas/logs/$RUN/"; do
  aws s3api list-object-versions --bucket "$BUCKET" --prefix "$prefix" \
    --query 'DeleteMarkers[?IsLatest].[Key,VersionId]' --output text |
  while read -r key version; do
    [ "$key" = None ] && continue   # what aws prints when it finds none
    aws s3api delete-object --bucket "$BUCKET" --key "$key" --version-id "$version"
  done
done
```

The bucket's name is `BucketName` under **Outputs** of the stack `Elrio`, in the
CloudFormation console. S3 marks a file as deleted and keeps it, and the commands remove that
mark. For all of elrio's files, use the one prefix `cas/`.

If a file was replaced, open it in the S3 console, choose **Versions**, and delete the newest
one. elrio never takes a replaced file for the right one, because it checks each file when it
reads it.

To delete something for good before the 90 days are over, such as a client's data, switch on
**Show versions** in the S3 console and delete every version of it.

The database has a backup of its own for each of the last 7 days, in the RDS console.

## Take it down

```sh
elrio cloud down
```

This removes the server, the workers and the web address. Your files, the history of every
run and people's accounts stay. The database still costs about $12 a month, and the files
what they did before.

elrio says that the install is down once AWS has ended the server and the load balancer. If it
can't see that, it names what may still run, so that you can end it in the EC2 console. AWS
doesn't record an end that you do by hand, so elrio names it again if you repeat the command. If
you stop the command half-way, AWS carries on, and the same command shows how it ended.

**With elrio 0.4.0 or older,** the server and the load balancer may still run after
`elrio cloud down`, at about $55 a month, even if it said that the install is down. Update elrio
on your own computer and run `elrio cloud down` again. We found this in AWS's documentation and
in tests without AWS.

It refuses while a run is going. `elrio cloud up` brings everything back, on the newest release.
To stay on the one you had, add `--version` with its number.

### Delete everything

elrio has no command for this, because a mistake couldn't be undone. Someone with admin
rights does it in the AWS console:

1. Run `elrio cloud down`.
2. In RDS, take a last snapshot of the database if you might want its history. Then choose
   **Modify**, switch off deletion protection, and delete the database.
3. In CloudFormation, delete the stack `Elrio`. It is expected to end with `DELETE_FAILED`,
   because AWS works through the `elrio-install` role, which can't delete everything. Delete the
   stack again, and choose to keep the parts that AWS lists as failed. The next step removes
   them.
4. Delete what is left, if you are sure:
   - the S3 bucket. Empty it first with **Empty**, which removes the old copies too
   - the user pool in Cognito. Delete its domain first if AWS asks for that
   - the database password in Secrets Manager, and `elrio/pipelines-deploy-key` if you made it
   - the hosted zone in Route 53, if you made one only for elrio, and the `NS` record that leads
     to it
   - the stack `elrio-install-role`

`scripts/strays.sh` (below) lists what is still there of the parts that elrio made. It doesn't
know the hosted zone or the deploy key. We haven't tried these steps on AWS yet.

## Scripts for looking inside

They need the AWS command line and a copy of elrio's repository:

```sh
git clone https://github.com/elrio-io/elrio.git
cd elrio/deploy/aws
cp settings.example.env settings.env
```

Write your AWS profile, region and install name in `settings.env`. Then run any of these from
that folder:

| Command | What it does |
|---|---|
| `scripts/ui.sh` | [Opens elrio through a tunnel](#open-elrio-without-a-web-address) |
| `scripts/orch.sh 'elrio status'` | Runs a command on the server |
| `scripts/workers.sh 2` | Starts two workers by hand. `0` ends them all at once, with the steps they are running |
| `scripts/strays.sh` | Lists what AWS still has under elrio's name |
| `python3 scripts/rotate-db-password.py` | Gives the database a new password |

### Open elrio without a web address

First install the [Session Manager
plugin](https://docs.aws.amazon.com/systems-manager/latest/userguide/session-manager-working-with-install-plugin.html)
for the AWS command line. Then, in the folder above:

```sh
scripts/ui.sh
```

Leave it running, and open http://localhost:8080. Everyone who uses elrio this way needs the
scripts and a login to your AWS account.

### Change the database's password

Do this if someone may have seen it. The script needs admin rights and refuses to start while
a run is going. It never shows the password. If it stops halfway, run it again.

## Limits of the worker machines

- Workers are spot machines, which AWS sells for less and can take back at any time. elrio
  then [runs the step again](failed-runs.md) on another one.
- A worker takes no new steps after 24 hours, and is ended after three days even if a step is
  still running. Otherwise a step that hangs would cost money until somebody noticed. A step
  that needs more than about two days may not finish.
