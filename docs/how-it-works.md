# How it works

This page explains what elrio does with a pipeline, and why. To write one, see
[Write a pipeline](writing-pipelines.md). To start and follow runs, see [Run and
follow pipelines](running.md). [Status](status.md) says what works today.

The examples use a toy pipeline of three steps. `repeat` repeats a short list of
words, `transform` changes them to upper case, and `count` counts the lines. Our
tests run every command on this page and compare what it prints, so the output
you see is real. A `…` stands for text that changes from run to run, or that we
cut short.

## Why the web UI and the engine are one program

The person who started elrio had built a web UI around a workflow engine
several times, for different teams. Each time, the lab needed much the
same thing. Pick a folder of FASTQ files, check the samplesheet before
spending money on a run, then open the report when it's ready.

That web UI comes with elrio, even on your laptop. And because elrio also
runs the steps and manages the machines, you can follow a failed sample
all the way down to the worker. Did the script exit with an error? Did it
run out of memory? Did AWS take the machine back?

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/failed-step-dark.png">
  <img width="720" src="images/failed-step-light.png" alt="The page of a failed step for the sample kidney_2: its peak memory, the error that its two read files hold different numbers of reads, and its log.">
</picture>

The samples in this picture are made up, and small stand-in programs take the
place of the real tools.

A coding agent gets the benefit of that integration too. Ask it to
investigate the failed sample and it can read the step's log and memory
measurements alongside the code it's helping you change. It can link you
to the same evidence in your browser. When you're ready to test the fix,
elrio can tell you which work you'd have to repeat.

## Why a pipeline is a JSON file

Suppose you change the color of a plot. You know you shouldn't have to
process every sample again. How does elrio know?

The pipeline file tells elrio which files each step reads and writes.
It can draw the graph before a run starts and show you how far a change
could travel. If a step produces the same files as before, the next step
may be able to reuse its old results too.

You can write the file yourself or ask a coding agent to draft it. Both
can check it against the [schema](../schema/spec.schema.json). The trade-off
is that JSON gets verbose and has no comments. We keep the analysis itself
in ordinary scripts. [Write a pipeline](writing-pipelines.md) walks
through a complete example.

## A pipeline becomes a plan

A pipeline file says which program each step runs, on which files, with which
settings. It leaves some things open. A container tag such as `fastp:1.3.6` can be
moved to a different image, and a file can be overwritten while its name stays
the same.

So before anything runs, elrio makes a plan. It reads every input file and
computes a fingerprint, a 64-character code that changes if a single byte does.
It looks up the exact image behind each container tag. If a step uses a list of
packages, the plan records the container that was built from it. The plan has a
fingerprint of its own, the plan hash:

```console
$ elrio plan spec.json
9e9b882c05c9b1088096c7908d43b2d4806e53f31a305485fa7f3de9a26d24d0
```

If you and a colleague get different results, compare the plan hashes first. If they
match, you ran the same software on the same data, wherever each of you keeps the
files.

If they differ, look further before you blame the software. When a step lists its
packages, each computer builds its own container, and two builds of the same list
have different fingerprints. An Apple laptop and a Linux server also get different
hashes, because the plan records the type of processor. People who share a server
share its containers, so there the hashes do match.

elrio reads every file to make the plan, except files in S3. For those it uses the
size and the tag that S3 keeps for each file, because downloading 100 GB to make a
plan would take too long. It computes its own fingerprint later, while copying the file, and stops the
run if the file has changed since the plan.

## Each step runs in a sealed container

A step can read its own inputs and write to its own output folder. It can't reach
the network, and it can't see the rest of the machine. The time zone and language
settings are fixed, and each step gets a random seed that depends on its inputs, so
it gets the same seed next time.

We cut off the network because of steps that download things. A step that fetches
the latest gene annotation gives one answer today and another next month, and
nothing in the pipeline shows why. It also fails on the day the website is down.
In elrio that file has to be an input, so it is copied and recorded like any other.

elrio puts the inputs in place before a step starts and collects the outputs after
it ends. The step never talks to S3 itself. Nextflow offers Fusion for this, a file
system that lets a step read S3 directly, but it needs network access inside the
container. Copying costs some time and disk. Most bioinformatics tools read their
whole input anyway, and a machine keeps shared files such as a genome index for the
next step that needs them.

A script stops at its first error, and that includes every tool in a pipe. Take
`bwa mem … | samtools sort …`. If bwa crashes halfway, samtools sorts whatever it
received and ends normally. A check on the last tool alone would accept a BAM file
with half the reads missing. The cost is that a `grep` that finds nothing also
stops the script, so you write `grep PASS calls.vcf || true` where that is fine.

## Every run runs every step

Run the toy pipeline twice and it does all the work twice:

```console
$ elrio pipelines new toy
added pipeline toy, code TOY: its runs are TOY-1, TOY-2, …, and its draft runs TOY-DRAFT-1, …
$ elrio run spec.json
run TOY-DRAFT-1  plan 9e9b882c…
  count                committed  executed
  repeat               committed  executed
  transform            committed  executed
Succeeded
$ elrio run spec.json
run TOY-DRAFT-2  plan 9e9b882c…
  count                committed  executed
  repeat               committed  executed
  transform            committed  executed
Succeeded
```

Some workflow engines would have skipped the second run's steps, because nothing
had changed. elrio did that too at first, and we took it out. Some tools give a
slightly different answer each time, and automatic reuse hides that. It also means
that the results in front of you may come from a run you have never heard of. If
you rerun an analysis to check it, elrio really does run it again.

This costs computer time. When you would rather save it, name the run to reuse:

```console
$ sed -i.bak 's/"upper"/"lower"/' spec.json
$ elrio plan spec.json --reuse-from TOY-DRAFT-2
plan 56638786…  reusing from …
  repeat               reused
  transform            to run: its param mode changed (upper → lower)
  count                to run, unless transform's output comes out the same
1 reused, 2 to run
$ elrio run spec.json --reuse-from TOY-DRAFT-2
run TOY-DRAFT-3  plan 56638786…  reusing from TOY-DRAFT-2
  count                committed  executed
  repeat               reused from TOY-DRAFT-2
  transform            committed  executed
Succeeded: 1 step reused from TOY-DRAFT-2
```

A step can be reused when its container, command, settings and input files are all
the same as before. Memory and CPUs don't count, because they shouldn't change the
answer. That helps when a 20-hour run fails at hour 14 because one step ran out of
memory. Raise that step's memory, run it again with `--resume`, and only that step
and the ones after it run. The number of threads does count, because some tools
write different output with a different number.

elrio looks at the files themselves. If a changed step happens to write exactly the
same bytes as before, the steps after it can still be reused.

The new run gets its own copy of whatever it reuses, so deleting the older run later
breaks nothing.

## Nothing half-finished is kept

A step writes to a scratch folder. When it succeeds, elrio checks that every
output the pipeline promised is there, copies them into storage, and only then adds
an entry to the history saying the step is done. That entry is what makes a result
exist. If the machine dies one second earlier, the step counts as never having run.

Without this, a crash can leave a BAM file that looks finished and is missing its
last chromosome. The next step reads it without complaint.

## Files are stored by fingerprint

elrio keeps every input, result and log in one place, which it calls the store. On
your laptop that is a folder, `.elrio` in your home folder. On AWS it is an S3
bucket. Each file is named after its fingerprint, so anyone can check with a
standard tool (`b3sum`) that a file hasn't changed since the step wrote it. elrio
checks every file it hands to a step in the same way.

Each run has a folder of its own in the store. Two runs that make the same file each
keep a copy. That uses more space, and it means you can judge or remove one run
without wondering which others depend on it. Files from outside, such as your
FASTQ files, are copied in once and shared by all runs.

A store belongs to one database. If you point your laptop at the team's bucket by
mistake, elrio refuses before it writes anything. Otherwise your laptop could tidy
up files that belong to the team's runs.

## Every file can be traced

Everything that happens goes into a history: a run started, a step failed, a file
was stored, someone approved a request. The database refuses to change or delete an
entry, so the history still says what happened even if someone would like it not to.

To find out where a file came from, ask with its fingerprint:

```console
$ elrio provenance 4791a598210f9cdfcf76c8666fd0f0e2e6a64ea664cc603eb28e5164c2e138b1
4791a598…  <- step transform (outputs: out)
  task fc73e374…  run …  hermetic false
  param delay_ms = 0
  param mode = upper
  input src (src) = 5f251cdc…
…
```

Add `--recursive` to follow each input back to the files you started with. The web
pages show the same thing for any result. `hermetic false` is there because the toy
steps run without containers, which only our tests do.

The history and the list of waiting steps are in Postgres, on a laptop as well as
on AWS. We started with SQLite on laptops and dropped it, because running two
databases meant building and testing everything twice. The cost is that you need
Docker on your laptop, where elrio starts the database for you.

## A failure says what went wrong

Every failed step gets one cause. The usual ones are:

- AWS took its machine back.
- The machine broke, for example because its disk failed.
- It ran out of memory.
- It ran out of disk.
- It ran out of time.
- The tool itself reported an error, in which case elrio quotes the line.
- The script ended normally without writing a file it had promised.

elrio checks for a lost machine or a full disk before it blames the tool, because
those often show up as a confusing error from the tool. It can tell these apart
because it runs the machine and the container as well as the pipeline.

The first two causes have nothing to do with your pipeline, so elrio tries the step
again on another machine, up to three times in all. For the others, running it
again unchanged would waste money, so the step fails and the run says why.

elrio measures memory, CPU and disk every five seconds while a step runs, and keeps
the readings. If a step ran out of memory you can see whether it climbed slowly or
jumped at the end. Every log is kept too, including logs of steps that succeeded,
because the line that explains a strange result is often a warning in a step that
"worked".

## Checking whether a result repeats

`elrio compare` goes through two runs step by step:

```console
$ elrio compare TOY-DRAFT-1 TOY-DRAFT-3
compare …  …
  count                differs: its input src changed
  repeat               same
  transform            differs: its param mode changed (upper → lower)
```

In the browser, open a run, press ⋯ and choose "Compare with another run". The page
also shows which input files and settings differ, and links to both versions of each
file that isn't the same. It can't compare the rows of two samplesheets, because a
run's history says only where its samplesheet was, so it tells you when to look there
yourself.

If a step failed in one of the runs, elrio says so, because a missing result is no sign
that the results agree.

If a step differs and nothing about it changed, the tool itself doesn't repeat
exactly. We tested common tools to see which do. Alignment with bwa, and sorting and
indexing with samtools, gave the same bytes on two different machines. So did variant
calling with bcftools, once we told it to leave the date out of its header. fastp's
HTML report contains the time, so it always differs. [The full
results](../examples/determinism-survey/README.md) have the details.

Salmon doesn't repeat exactly. In two runs on the same data, 4,066 of 114,672 gene
counts differed, and 17 of those by more than one read and 1%. `elrio compare` will
tell you that the files differ, but it can't yet tell you whether the difference is
small enough to ignore.

## Many machines

On AWS, steps go into a queue. Worker machines take steps from it, and elrio starts
and stops the machines as the queue grows and shrinks. Workers are spot machines,
which are much cheaper, and which AWS can take back at any time. When that happens,
the step goes back into the queue.

We wrote our own workers because AWS Batch chooses the machine for each step without
knowing which files are already there. elrio's workers prefer steps whose inputs
they already have, so the steps for one sample tend to stay on one machine. In a
small test, two workers downloaded 76 bytes this way, and at least 1.9 MB without
it. A genome index of 30 GB makes the difference larger. The cost is that we have to
manage the machines ourselves, including the ones that fail while starting.

A machine can also freeze in the middle of a step. If elrio hears nothing from it for
about 8 minutes, it ends the machine and starts another if steps are waiting. The step
runs again from its beginning. That also happens if only the machine's network was down
for that long. We accept this because a frozen machine costs money, and a run
could otherwise wait a day for a new one.

When several runs share the machines, each is promised a share. If a colleague
starts 6 samples while your 96 are running, their next step gets the first free
room. In a simulation, the small run finished in 3.5 hours instead of 7.1, and the
large one took 8.2 hours instead of 7.8.

If S3 or the database goes away for a few minutes, steps keep running and elrio
saves their results when it comes back.

## Inputs are copied first

elrio copies each S3 input into its own store before a step uses it, even from
well-known public buckets. The owner of a public bucket can change or delete a file
at any time. If your run read it in place, last month's analysis might not run again.

The first run waits for the copy. In one RNA-seq run, four workers copied 98 GB in
about 11 minutes. Later runs use the copy that is already there. elrio doesn't
accept `https://` links yet, so put files in S3 or on your disk first.

If an input can't be copied, for example because someone deleted it, elrio leaves
out the steps that need it and finishes the others. A 40-minute index build isn't lost
because one sample's file is missing. The run still ends as failed and names the
input. Once the file is back, `--resume` runs the steps that were left out.
The cost is that a run which can't fully succeed goes on using machines until the other
steps are done. Stop it yourself if you don't want them.

## Agents ask a person first

An AI agent such as Claude can look at everything you can: runs, logs, files and
pipelines. Starting a run, stopping one, or reusing earlier results costs money or
changes what your results are based on, so elrio asks you before it lets the agent
do that. Some things an agent can never do, such as approving its own request or
giving someone an account.

This is where every team starts, because it is easier to trust an agent with more
later than to undo what it did. We expect many teams will soon let agents do most
of this alone. Changing the rules [isn't built
yet](https://github.com/elrio-io/elrio/issues/100).

The rules cover what an agent does through elrio's own connection. [Run and follow
pipelines](running.md#with-an-ai-agent) says what they can't stop.

## Coming from Nextflow

| In Nextflow | In elrio |
|---|---|
| A process | A step |
| A channel | An input that names another step's output |
| `main.nf` | `pipeline.json`, with your scripts as separate files |
| The work folder | The store. elrio keeps every result there, so there is no `publishDir` |
| `-resume` | `--resume` for a run that failed, or `--reuse-from` for any run you name |
| Queue settings and executors | None. elrio runs its own machines on AWS |
| Seqera Platform | The web pages in `elrio serve` |

Resuming behaves differently. By default, Nextflow recognises an input by its path,
size and the time it was last changed, so moving or copying a file can make steps
run again. elrio looks at the contents, so moving a file changes nothing.

You can't run a Nextflow pipeline in elrio, and we don't plan to run Nextflow
underneath. There would again be two tools to look through when something fails. To
move a pipeline, you take the command and container of each process and write them
as steps.

A few things Nextflow does that elrio doesn't: it runs on university clusters and on
Google Cloud and Azure, and a pipeline can decide while running how many steps to
start. nf-core also has more than a hundred reviewed pipelines, and elrio has two
small examples.

For how all this is built, read [ARCHITECTURE.md](../ARCHITECTURE.md).
