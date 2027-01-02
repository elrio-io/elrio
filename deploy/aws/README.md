# Set up elrio on AWS

At the end of this page your team has its own elrio server, in your own AWS account, and
has run a first pipeline on it. It takes about an hour, and 20 minutes of that is waiting
for AWS.

We use elrio on AWS ourselves, but we haven't yet tried this page from start to finish on
an account that never had elrio. If a step goes wrong, please [open an
issue](https://github.com/elrio-io/elrio/issues).

## What you get, and what it costs

| | Cost |
|---|---|
| A small server, for the web UI and for starting runs | About $35 a month |
| A database, for the history of every run | About $12 a month |
| A web address, if you want one | About $20 a month |
| Storage (S3) for all your files | About $2.30 a month for each 100 GB |
| Worker machines that run the steps, with 8 processors and 32 GB of memory | About $0.25 an hour for each, and nothing when idle |
| [Larger worker machines](../../docs/look-after-aws.md#choose-the-largest-worker-machine), only for steps that need them | Up to $0.50 an hour for each, and nothing when idle |

elrio starts workers when steps are waiting, and each one ends itself after 15 minutes with
nothing to do. There are never more than four, unless you raise the limit. AWS emails you
when the month's cost reaches 50, 80 and 100% of a budget that you set. The budget counts
everything in the AWS account, also what has nothing to do with elrio.

Everything stays in your account. elrio's makers can't see it.

## What you need

- elrio on your computer ([step 1 here](../../docs/first-pipeline.md#1-install-elrio))
- The [AWS command line](https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html),
  signed in to your account. `aws sts get-caller-identity` prints the account's number if it
  works
- For step 1, someone with admin rights in the AWS account

## 1. Make the elrio-install role

elrio never gets admin rights in your account. It works through a role, which is a set of
permissions that an admin makes once. The admin runs:

```sh
curl -fsSLO https://raw.githubusercontent.com/elrio-io/elrio/main/deploy/aws/install-role.json
aws cloudformation deploy --stack-name elrio-install-role --region us-east-1 \
  --template-file install-role.json --capabilities CAPABILITY_NAMED_IAM
```

It has worked when the last line says `Successfully created/updated stack -
elrio-install-role`.

The role can set up and change elrio. It can't delete your files, your database or your
accounts, and it can't make anyone an admin. Your IT team can read
[the file](install-role.json) first.

Anyone in the account whose own permissions let them assume the role can use it. To allow
only one user or role, add `--parameter-overrides TrustedPrincipal=<their ARN>`.

elrio can't read your other S3 buckets until an admin [names them
here](../../docs/your-buckets.md).

## 2. Choose how people reach it

**With a web address,** such as `https://elrio.lab.example.com`, people open elrio like any
other site. This is the easier way for a team. You choose who can reach it:

- **Only the internet addresses that you list,** such as your office's. This is the safer
  choice, because nobody else can even see the sign-in page.
- **Everyone who signs in, from anywhere.** AWS then asks each person for a password and a
  code from an authenticator app before they reach elrio. Choose this if people work from
  places whose address changes.

**Without one,** nothing can reach elrio from the internet. Each person opens [a
tunnel](../../docs/look-after-aws.md#open-elrio-without-a-web-address) from their own
computer. You can skip the rest of this step, and add an address later.

For an address, AWS has to manage the names under a domain of yours. Use a part of the
domain that nothing else uses, such as `lab.example.com`, so that your website and email
aren't affected:

```sh
aws route53 create-hosted-zone --name lab.example.com --caller-reference elrio-1
```

The answer lists four name servers under `NameServers`. Where you manage `example.com`, add
an `NS` record for `lab` with those four. Go on when this command lists the same four:

```sh
dig +short NS lab.example.com
```

If you chose a list, find the internet address that your office or VPN uses, for example at
https://checkip.amazonaws.com. You need it in the next step.

## 3. Start it

Put in your own region, email addresses and web address:

```sh
elrio cloud up --region us-east-1 \
  --alert-email alerts@example.com \
  --admin-email ada@example.com --admin-name "Ada Lovelace" \
  --address elrio.lab.example.com --allow-from 203.0.113.7,198.51.100.0/24
```

Leave out the last line if you don't want a web address. `--allow-from` is the list of
internet addresses that can reach elrio. We suggest a list because elrio [hasn't had an
independent security review](../../SECURITY.md) yet. To let people sign in from anywhere,
write `--allow-from anywhere`.

elrio shows what it will make and what that costs, and asks before it does anything:

```
Set up elrio 0.4.0 as the install Elrio in us-east-1:
  a private network, a bucket for every input, result and log,
  a database for every run's history (backed up daily),
  sign-ins for people, a server machine, and workers that start
  as work arrives (at most 4) and end themselves when idle.
  …
```

After you agree, it takes about 20 minutes. At the end it says `is up at` and the address.

## 4. Sign in

The admin gets an email from AWS, called "Your elrio login", with a first password. Open the
web address, sign in with it, and choose a password of your own. If you chose
`--allow-from anywhere`, AWS also shows a code to scan with an authenticator app, such as
Google Authenticator or 1Password, and asks for a code from it at each later sign-in. It
may let you in once before you have set that up.

Then connect your terminal:

```sh
elrio login https://elrio.lab.example.com
```

If you have no web address, [open the
tunnel](../../docs/look-after-aws.md#open-elrio-without-a-web-address) first. Then use
`http://localhost:8080` here and in step 5.

## 5. Run a first pipeline

This adds a small example that counts sequencing reads. The server fetches it from elrio's
own repository:

```sh
elrio pipelines add reads github.com/elrio-io/elrio//examples/reads@main \
  --version 1.0 --api https://elrio.lab.example.com
```

Your browser opens and asks you to approve it. Then open **Pipelines** in elrio, choose
**reads** and press **New run**. The example brings its own data, so you don't have to fill
in any files.

The first run takes several minutes, because a worker machine has to start. When it says
that it succeeded, open `reads.tsv` under **End results**:

| sample | reads |
|---|---|
| kidney_1 | 143 |
| liver_1 | 120 |
| liver_2 | 95 |

Your server works.

## If something goes wrong

| You see | What to do |
|---|---|
| `cannot work through the role …` | Step 1 isn't done in this AWS account, or you aren't allowed to use the role. Ask whoever did step 1 |
| `no Route 53 hosted zone in this account holds …` | The address must be one part longer than the name in step 2: `elrio.lab.example.com` for `lab.example.com` |
| It waits much longer than 20 minutes, with a web address | AWS is checking that the domain is yours. See if the `dig` command in step 2 lists the four name servers |
| `is a setup that did not finish` | [Clear away the failed setup](#a-setup-that-did-not-finish) |
| The web address doesn't load | Your internet address may have changed. [Let the new one in](../../docs/look-after-aws.md#get-back-in-when-your-internet-address-changes) |
| A run waits, and its page says that AWS doesn't allow enough processors | New AWS accounts have a low limit. The page says what to ask AWS for |

### A setup that did not finish

**Only do this if the first `elrio cloud up` failed.** An install that your team already uses
can give the same message after an upgrade goes badly wrong. Its stack must not be deleted.
[Open an issue](https://github.com/elrio-io/elrio/issues) for that.

After a first setup that failed, someone with admin rights follows [Delete
everything](../../docs/look-after-aws.md#delete-everything) from step 2, and keeps the stack
`elrio-install-role` and the hosted zone. Then run step 3 on this page again.

A database can be left behind, which costs about $12 a month.

## Every setting

| Setting | What it is | Unless you say otherwise |
|---|---|---|
| `--alert-email` | Who gets emails about the budget | You have to give it |
| `--admin-email`, `--admin-name` | The first admin | You have to give them |
| `--region` | Where in the world it runs | The region of your AWS profile |
| `--address`, `--allow-from` | The web address, and who can reach it: a list of internet addresses, or `anywhere` | None |
| `--max-workers` | The most worker machines at once | 4 |
| `--largest-worker-gb` | The [largest worker machine](../../docs/look-after-aws.md#choose-the-largest-worker-machine) that may start, by its memory: 32, 64, 128 or 256 | 128 |
| `--budget-usd` | The monthly budget, in US dollars | 50 |
| `--public-data` | Public S3 buckets that machines may read | `ngi-igenomes` |
| `--data-buckets` | [Your own S3 buckets](../../docs/your-buckets.md) that machines may read. An AWS admin opens each one first | None |
| `--logins` | Whether people have to sign in | `true` |
| `--stack` | The install's name in AWS, starting with `elrio` | `Elrio` |

You can [change them later](../../docs/look-after-aws.md#change-a-setting), except the first
admin, the region and the install's name.

## Next

- [Let people sign in](../../docs/sign-in.md), to add your colleagues
- [Use your own S3 buckets](../../docs/your-buckets.md), to start runs on the files in them
- [Share a pipeline with your team](../../docs/share-a-pipeline.md), to add your own
- [Look after elrio on AWS](../../docs/look-after-aws.md), for upgrades, deleted files and
  taking it down
