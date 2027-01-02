# Update elrio

On a laptop, run the install command again:

```sh
curl -fsSL https://github.com/elrio-io/elrio/releases/latest/download/install.sh | sh
```

On AWS, an admin runs [`elrio cloud upgrade`](look-after-aws.md#upgrade).

If several computers and servers use the same database, update all of them together.
Otherwise the older ones can stop being able to list runs or pipelines. No data is damaged,
and updating them fixes it.

If you run your own Postgres, elrio stops after an update and asks you to run
`elrio db migrate`. With any other setup it updates the database by itself.

## From 0.5.0 or older to a newer version

**On AWS, a step can now get a larger worker machine, which costs more.** Until now every worker
had 32 GB of memory, and a step that asked for more ran there anyway, alone. Now it gets a machine
with 64 or 128 GB, for up to about $0.50 an hour. A step that asks for more than 116 GB or 16
processors is refused before its run starts. To change the limit, add `--largest-worker-gb` to the
upgrade: 32 starts no larger machines than before, and 256 allows more. [Choose the largest worker
machine](look-after-aws.md#choose-the-largest-worker-machine) has the sizes. Update elrio on your
own computer first, because an older one doesn't know this setting.

## From 0.4.0 or older to a newer version

**Before you upgrade AWS, update elrio on your own computer.** With 0.4.0 the upgrade itself goes
through, but the command doesn't understand the newer server's answer. It waits up to 20 minutes,
says that the server "did not answer", and leaves the upgrade out of the install's history.

**Upgrade AWS soon, because this closes a security hole.** In 0.4.0 and older, a harmful package
in a pipeline's package list could use the AWS rights of elrio's machines while elrio built the
pipeline's container. It could then read and change the files and runs of every project.

**Values in commands work in a new way, which closes another hole.** In 0.4.0 and older, text in a
samplesheet became part of a step's script, so it could change what the step runs. Now a program
gets each value [as one argument](pipeline-json.md#values-in-a-command). For your pipelines, this
means:

- Steps that finished before the update can't be reused, once, because every step has a new
  identity. Old runs and their files stay as they are.
- A param that holds several options as one text, such as `"--gzip --fastqc"`, no longer works. Write
  them in the command, or as a list: `["--gzip", "--fastqc"]`.
- elrio refuses a pipeline that has text from a samplesheet in single quotes, `[[ … ]]` or another
  place where it could be read as code, and says how to write it.

**Update the `elrio-install` role when an admin has time.** This upgrade works without it, but a
later one may need the role's new permission. Someone with admin rights runs [step 1 of the AWS
page](../deploy/aws/README.md#1-make-the-elrio-install-role) again, with the same options as the
first time.

**To choose files from your own S3 buckets on AWS,** the role has to be updated first. [Use your
own S3 buckets](your-buckets.md) has the two commands. `--public-data` never opened a bucket in
the same AWS account as elrio, and still doesn't.

**If you run elrio on AWS with `--allow-from 0.0.0.0/0`,** the address is open to everyone.
After this upgrade AWS asks each person to sign in with an authenticator app first. Read [Let
people sign in from anywhere](look-after-aws.md#let-people-sign-in-from-anywhere) before you
upgrade, or give a list of addresses with `--allow-from`. A list with a very wide range in it,
such as `128.0.0.0/1`, is refused.

**Update every computer and server that shares a database** before anyone does one of these,
because 0.4.0 and older can't read the result:

- Starts a run on worker machines. If its server machine restarts, a newer elrio [carries the
  run on](failed-runs.md#the-run-says-interrupted), and the older one can't show that run, or a
  list with it in. It says ``unknown variant `run_taken_over` ``.
- [Cleans up a run](free-space.md). The older elrio can't show that run, or a list with it in.
- Adds a pipeline that marks an output with `"result": true`. The older elrio can't list or
  start any pipeline.

**Runs that are going during the update are lost if their machine restarts,** as before. Only
runs that the newer elrio started are carried on.

The same goes for a pipeline that has [settings](settings.md), an optional input or an
`otherwise`. Once one is added, an older elrio can't list or start any pipeline. After a run of one,
`elrio status`, `elrio runs` and `elrio compare` fail in the older elrio too, for every run, and say
``unknown field `settings` `` or ``unknown field `left_out` ``.

**On AWS, run `elrio cloud upgrade` before you clean up runs.** It sets how long AWS keeps the
files that a cleanup deletes: 7 days, and 90 for all others.

## From 0.3.0 or older to a newer version

**Before you upgrade AWS, update elrio on your own computer.** Then allow 15 extra minutes.
This one upgrade makes the bucket [keep deleted files](look-after-aws.md#get-a-deleted-file-back).
It waits for the runs that are going, and then for AWS to finish the change. Runs that
someone starts meanwhile begin when it is done.

**Update every computer and server that shares a database** before anyone does one of these,
because 0.3.0 and older can't read the result:

- Adds a pipeline that has a `description` or a `prefill`, or uses `"from": "tables.…"`. The
  older elrio can't list or start any pipeline.
- Adds or runs a pipeline that has a step that makes a [table for later
  steps](repeat-a-step.md#for-each-thing-that-an-earlier-step-finds). The older elrio can't
  list or start any pipeline, or show that run.
- Runs a pipeline with an input that can't be copied. The older elrio can't show that run,
  or a list with it in, and says ``unknown variant `input_failed` ``.
- Rejects a run without giving a reason. The older elrio can't show its list of runs.

**Check pipelines that list the samplesheet twice,** once under `tables` and once under
`inputs`. They no longer start with a new samplesheet alone, because the steps that read
the input used to get the old one. elrio says which input it is. Give the new file for both,
or have the step read [the whole samplesheet](write-a-pipeline.md#common-problems-with-scripts).

**Check your pipelines for a name used twice,** such as two steps called `trim`. elrio used
to keep the last one and drop the first without saying so. Now it refuses to run or add that
`pipeline.json`, and says which name it is and on which line. Rename or remove one.

A version that you added before updating still starts, without what was dropped and without a
warning. To check one, run `elrio plan` with the folder or git address it was added from. If a
name is there twice, elrio says so before anything else. Correct the file, add it as a new
version, and [retire the old one](share-a-pipeline.md#choose-the-version-people-get). The old
version's runs may have missed a step.

**Rename a pipeline's input or samplesheet if it is called `api`.** A pipeline with that name
in it no longer starts, because `--api` is now an option of every command.

## From 0.2.4 or older

On a server with logins, elrio now refuses a pipeline that has a step without a container, or
that names a file outside its own folder. [Rules on a
server](share-a-pipeline.md#rules-on-a-server) says what to change.

Everywhere, a step now fails if one of its outputs is a link that leads out of the step's own
folder. Write the file itself there.
