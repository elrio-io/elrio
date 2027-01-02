# Start a run in the browser

This page is for anyone who has files to analyze and a pipeline that somebody else set
up. You choose the pipeline, tell it where your files are, check what will happen, and
start. You don't need a terminal.

## Before you start

- **The address of your team's elrio**, such as `https://elrio.example.com`. Ask whoever
  set it up. If you use elrio only on your own computer, run
  `elrio serve --allow-launch` in a terminal and open http://127.0.0.1:8080.
- **Your files in S3**, the storage of your team's AWS account. On your own computer,
  they can also be in an ordinary folder.
- **An account that may start runs.** If the last step says that you can't, ask an admin
  to give you the [Launch role](sign-in.md#who-can-do-what).

## 1. Choose the pipeline

On the **Runs** page, press **New run** and choose a pipeline. To read about one first,
open **Pipelines** and click its name. Its page shows what it needs and what each step
does.

## 2. Give it your samples

Most pipelines start from a samplesheet: a table in a CSV file, with one row for each
sample. The form lists the columns it must have. For example:

```
sample,group,fastq
liver_1,control,s3://lab-data/batch-3/liver_1.fastq.gz
liver_2,treated,s3://lab-data/batch-3/liver_2.fastq.gz
```

Type where the samplesheet is, or press **Browse** to find it. On your team's server, Browse
lists the S3 buckets that your projects can use. If it asks for an address, no bucket is
connected to your projects yet, and an admin can [connect one](your-buckets.md). For a public
bucket, or on your own computer, type the bucket's address first, such as `s3://lab-data/`.

Excel can save a table as CSV. Choose the kind with commas, because elrio doesn't read
tabs or semicolons.

If you see an offer to fill in the samplesheet from a folder, you don't have to write
one. Choose a folder of FASTQ files, and elrio pairs them by name. It lists any file it
couldn't pair, so check that no sample is missing. The pipeline may have filled in some
of the other columns. Check that those values fit your samples, and change any that don't.

A sample that was sequenced over several lanes gets several rows with the same name.

## 3. Give it the other files

The next step asks for anything else the pipeline reads, such as a reference genome. If a
file says "Leave empty to use the pipeline's own", or that it is optional, you can skip it.

Some pipelines also have **Settings**, such as the shortest read to keep. They are filled in
with the pipeline's own values, so change only what you need. One that says "Required" has
no value until you choose it.

## 4. Check it

elrio now looks at every file. If one is missing, empty or listed twice, it tells you
which, and nothing starts until you fix it.

Then it shows your samples, how many times each step will run, and the steps that your
settings leave out. **Read the list of
samples.** elrio can't tell if two samples have swapped names, or if a sample is in the
wrong group.

## 5. Start it

Give the run a title that will mean something in six months, such as "Batch 3, second
sequencing". You can also put it in a [project](keep-track.md). If the files are in one of your team's own
buckets, you have to choose a project that may use them.

Press **Start the run**. Its page opens and updates by itself, so you can close it and
come back later.

## While it runs

The run's page shows each step, with how many samples are done. To stop the run, use the
button at the top of the page. The steps that finished are kept.

When it says **Succeeded**, [find your results](results.md). If it says **Failed**, [find
out why](failed-runs.md).

## Run it again

**Run again**, on the page of a finished run, opens the form with the same files and
settings filled in. It is the quickest way to correct one mistake in a samplesheet. The new run repeats
every step.
