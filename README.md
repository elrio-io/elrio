# elrio

elrio is an open-source workflow engine for bioinformatics, under the Apache 2.0
licence. We are building it for two things:

- **Scaling beyond your laptop.** Computational biologists can take an analysis
  from their laptop to many machines in the cloud without rewriting it, and give
  the people who use the results a web UI to start runs, follow them and explore
  what came out.
- **Durable, production-grade omics pipelines.** Start from a ready-made pipeline
  or your own scripts, and change any step to suit your assay. Runs carry on when
  a machine fails, and every file keeps a record of the inputs, script and
  software that made it.

The tools most teams use today were designed over ten years ago. They run the
steps, and leave you to find or build the rest: the cloud setup, the web UI for
starting and following runs, and a way to work out why last night's run
failed. elrio puts these in one program. Because it starts the machines and runs
the steps itself, it can tell you why a step failed, and which inputs, script
and software version made any file.

You list a pipeline's steps in a JSON file and keep your own scripts in Python,
R or whatever you use. You can start a run from the command line or a browser,
or ask an AI agent such as Claude to do it. An agent connected to elrio [asks
you](docs/running.md#with-an-ai-agent) before it starts one.

elrio is new. The first commit was on 20 October 2026, and nobody outside the
project runs it yet.

The name comes from *el río*, Spanish for "the river", and is said the same way.

## Why a new workflow engine?

Most teams choose between Nextflow, Snakemake and WDL. All three were designed
at least ten years ago, and people have built excellent pipelines with them,
such as the nf-core collection for Nextflow. A lot has changed since then, and
we wanted things that are hard to add to them now.

### One tool from the samplesheet to the machine

When a run fails overnight, the cause might be in the script, the settings or
the cloud machine. If each belongs to a different tool, you go through them one
by one. elrio starts the machines and runs the steps itself, so it can tell you
that a step ran out of memory, or that AWS took its machine away.

Nextflow has reports of each run, and since version 25.04 it can record where a
file came from, a feature it still calls experimental. In elrio that record is
always on.

### The everyday parts included

Workflow engines mostly leave the web UI for starting and following runs to
someone else, so teams buy one or build one. The person who started elrio has
built one several times, for different teams. elrio has a web UI built in. It can
make a samplesheet from a folder of FASTQ files, and check it for missing files
before the run starts.

### No downloads halfway through

Some pipelines download a file from a university website in the middle of a run.
When that website is down, the run fails, and there is nothing wrong with your
data or your pipeline. elrio copies every input into its own storage before a
step uses it, and steps have no network access. If a website goes down later,
your pipeline still has its copy.

### No new language to learn

Nextflow and WDL each have a language of their own, and Snakemake adds its own
rules to Python. That is one more thing for a scientist to learn, and in our
experience it is harder for AI agents to write. In elrio you write your scripts
in Python, R or whatever you use, and list the steps in a JSON file. elrio
itself is one program, with no Java to install.

The price is that you can't run your existing pipelines here, and there are few
ready-made ones. If what you use now works well for your team, that is a good
reason to stay with it.

## Why are pipelines JSON files?

elrio can read the whole file before it starts anything. That is how it draws a
graph of the steps, and how it tells you what a change will rerun. It also
catches mistakes early. Misspell `resources` and elrio stops before the first
step:

```
error: cannot parse pipeline.json: unknown field `resorces`, expected one of `kind`, `for_each`, …
```

AI agents write JSON well, and they can check their work against the
[schema](schema/spec.schema.json). We picked it over YAML because pipelines are
deeply nested. In YAML the nesting depends on indentation, so one wrong space
can change what a file means. With JSON you give up comments, and you type more
brackets.

## Who is it for?

Small biotech teams, where a few people do the science and also look after the
pipelines. A bigger team can use it too, but the tools for managing many teams
come later.

We only build for biotech. That lets us spend time on things like pairing FASTQ
files, which a general workflow engine would leave to you.

elrio is free, including everything you need to run, follow and debug a
pipeline.

## Try it

You need Docker, because every step runs in a container and elrio keeps its
history in a small database there. You also need a Mac or an x86-64 Linux
computer. Install elrio:

```sh
curl -fsSL https://github.com/elrio-io/elrio/releases/latest/download/install.sh | sh
```

The example pipeline compares gene expression in three treated and three control
samples. Its data is made up, and small enough to come with the code:

```sh
git clone https://github.com/elrio-io/elrio && cd elrio
elrio pipelines add expression ./examples/expression --version 1.0
elrio run expression
```

`pipelines add` builds two containers, one with Python and one with R and
DESeq2. That takes a few minutes the first time. The run itself takes about ten
seconds:

```
run EXPRESSION-1  plan 1cea3ec2bc88…
  check_reads[ctrl_1]  committed  executed
  check_reads[ctrl_2]  committed  executed
  check_reads[ctrl_3]  committed  executed
  check_reads[treat_1] committed  executed
  check_reads[treat_2] committed  executed
  check_reads[treat_3] committed  executed
  compare_groups       committed  executed
  report               committed  executed
Succeeded
```

To see the results, start the web UI with `elrio serve` and open
http://127.0.0.1:8080. In the run, open the `report` step. Two genes changed,
GENE003 up and GENE007 down, which is what the made-up data was built to show.

## Change something and run it again

Edit `examples/expression/scripts/compare_groups.R`, then ask what a new run
could take from the first one:

```
$ elrio plan ./examples/expression --reuse-from EXPRESSION-1
  check_reads[ctrl_1]  reused
  …
  compare_groups       to run: its input script changed
  report               to run, unless compare_groups's output comes out the same
6 reused, 2 to run
```

Use `elrio run` with the same options to run it.

Without `--reuse-from`, elrio runs every step, even if nothing changed. Some
tools give slightly different results each time, so whether an old result is
good enough is your decision. When you do reuse one, the new run records which
run it came from.

`elrio compare EXPRESSION-1 EXPRESSION-DRAFT-1` then lists which steps gave
different files, and why.

## Does it get the right answer?

We ran the salmon part of nf-core/rnaseq on its full-size test data, 8 human
samples, and compared the gene counts with the ones nf-core publishes. Between
86% and 95% of genes had identical counts, depending on the sample, and 99.9%
were within one read. [The write-up](deploy/aws/runs/rnaseq-nfcore/README.md)
has the scripts to repeat it.

## What it can't do yet

- It doesn't read Nextflow, Snakemake or WDL pipelines. You would have to
  rewrite yours in elrio's format.
- The only ready-made pipelines are two small examples, for gene expression and
  for finding mutations, and the RNA-seq pipeline we used for the comparison
  above.
- A run survives losing a worker machine, but it stops if the computer that
  started it does. On AWS that is the server machine. Finished steps are kept,
  and you resume the run yourself.
- The only cloud is AWS, and the only remote storage is S3.
- There is no program for ARM Linux. On Windows it should work inside WSL2,
  but nobody has tried.
- It hasn't had an independent security review. Read [SECURITY.md](SECURITY.md)
  before you put it on the internet.

[Issue 70](https://github.com/elrio-io/elrio/issues/70) lists what we are
building next, in order.

## Read more

- [How it works](docs/how-it-works.md)
- [Write a pipeline](docs/writing-pipelines.md)
- [Run and follow pipelines](docs/running.md), from a terminal, a browser or an
  agent
- [Set it up on AWS](deploy/aws/README.md)
- [What works and what doesn't](docs/status.md)

If something breaks, please [open an
issue](https://github.com/elrio-io/elrio/issues). To work on elrio itself, start
with [CONTRIBUTING.md](CONTRIBUTING.md).
