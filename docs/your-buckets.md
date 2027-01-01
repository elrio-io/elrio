# Use your own S3 buckets

This page is for whoever looks after an elrio that a team shares. At the end, people can
choose files from your team's own S3 buckets when they start a run, and only the projects
that you name can use each bucket. It takes about 15 minutes, plus the time of an elrio
upgrade.

On your own computer you don't need this page. elrio reads every bucket that your AWS
command line can read.

Each bucket is opened in two steps, often by two people:

1. An AWS admin lets elrio's machines read it.
2. An elrio admin connects it to projects. Until then nobody can use it, and that includes
   admins.

The examples use a bucket called `lab-data` and a project called `ATLAS`.

## 1. Let elrio read the bucket

This is for elrio on AWS. Someone with admin rights in the AWS account runs the following.
Name every bucket that elrio should read, with commas and no spaces, because the new list
replaces the old one:

```sh
curl -fsSLO https://raw.githubusercontent.com/elrio-io/elrio/main/deploy/aws/install-role.json
aws cloudformation deploy --stack-name elrio-install-role --region us-east-1 \
  --template-file install-role.json --capabilities CAPABILITY_NAMED_IAM \
  --parameter-overrides DataBuckets=lab-data
```

Use the region in which the stack `elrio-install-role` was first made. It has worked when
the last line says `Successfully created/updated stack - elrio-install-role`.

Then an elrio admin, who doesn't need admin rights in AWS, gives the install the same list:

```sh
elrio cloud upgrade --data-buckets lab-data
```

This also moves elrio to the newest release. Before you agree, check that the preview names
the right buckets:

```
  Its machines may read, and never change, these buckets of yours: lab-data.
```

The list can be at most 255 characters long.

If you run `elrio serve` on a server of your own, start it with `--data-buckets lab-data`
in place of both commands. It needs [logins](sign-in.md#set-up-sign-in-on-a-server-of-your-own)
and an AWS login that can read the bucket.

## 2. Connect it to a project

In the web UI, open the project and its **Members and folders** tab. Under **Your S3
buckets**, press **Connect a bucket** and choose the bucket. To share only a part of it,
give a folder, such as `client-a/`. Repeat this for each project that needs the files.

Tick **Let everyone use it** only if everyone who can sign in may see the files.

On a server of your own, you can do the same in a terminal on the server:

```sh
elrio buckets connect s3://lab-data/client-a/ --project ATLAS
elrio buckets
```

The second command lists what is connected.

## 3. Try it

Start a run and press **Browse** with the field empty. It lists the places that your
projects can use. Before the run starts, elrio asks for a project, and offers only the ones
that may use the files.

## Who can use the files

- A run can use a bucket only if its project is connected to it. This also holds for
  admins, because everyone in the project can open what the run read. A run in no project
  can use only what is connected to everyone.
- For the same reason, a run can't be moved to a project that may not use its files.
- If you disconnect a bucket, runs that have started go on, and their results stay. New runs
  can't use it.
- AI agents can use what the person they work for can use. They can't connect a bucket.

If a project also [lists S3 folders of its own](sign-in.md#keep-a-project-private), that
still counts: a folder that one project lists can't be used by people outside it.

## If something goes wrong

| You see | What to do |
|---|---|
| `it isn't connected to one you can use here` | An elrio admin does step 2 |
| `elrio isn't allowed to read …` | The AWS admin does step 1, or one of its two commands was left out or has another list. If the bucket has a policy of its own, that policy must allow elrio's machines too |
| `that release can't read your own buckets` | Update elrio on your computer, and don't ask for an older `--version` |

Two kinds of buckets need more:

- **A bucket in another AWS account.** Its owner has to allow the role of elrio's machines in
  the bucket's own policy. You still do step 1.
- **A bucket encrypted with a KMS key of your own.** elrio can't read it yet.

If a bucket is in another AWS region than elrio, AWS charges about $0.02 for each GB that is
read from it.
