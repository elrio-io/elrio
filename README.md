# elrio

elrio is an open-source workflow engine for bioinformatics. **Develop
pipelines on your laptop, run them at scale on AWS, and give your team a
web UI to run them themselves.**

Building a bioinformatics pipeline is only part of the work. You also need
somewhere to run it, a way for other scientists to use it, and a way to
figure out what went wrong when it fails. Most workflow engines leave much
of that to you.

elrio brings it all together in one program.

- **From laptop to AWS.** Develop and test locally with Docker. Run the same
  pipeline across multiple machines in your own AWS account, without
  rewriting it or managing workers yourself.
- **A built-in web UI.** Give scientists a way to prepare samplesheets,
  launch pipelines, follow runs and explore results without touching a
  terminal.
- **Designed for AI-assisted development.** An AI agent can help you write a
  pipeline, test changes and investigate failures. Because elrio manages both
  the pipeline and the infrastructure, the agent has access to the same
  information you use to debug a run.
- **Built for production.** Recover from worker failures, reuse completed
  work and trace every result back to the inputs, scripts and software that
  produced it.

Write your scripts in Python, R or whatever you already use. Describe how
they fit together in a [JSON file](examples/expression/pipeline.json).
There's no new programming language to learn.

elrio is free and open source under the [Apache 2.0 license](LICENSE).

The name comes from *el río*, Spanish for "the river", and is said the same way.

[Try it locally](#try-it) · [Develop with an AI agent](#develop-a-pipeline-with-an-ai-agent) · [Run on AWS](#share-the-pipeline-on-aws)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/run-dark.png">
  <img width="720" src="docs/images/run-light.png" alt="A finished RNA-seq run in the web UI: a graph of its steps, each marked as done, and beside it the eight samples of the salmon step with their times and memory.">
</picture>

The samples in the pictures on this page are made up, and small stand-in
programs take the place of the real tools.

## Why build the web UI and the engine together?

The person who started elrio had built a web UI around a workflow engine
several times, for different teams. Each time, the lab needed much the
same thing. Pick a folder of FASTQ files, check the samplesheet before
spending money on a run, then open the report when it's ready.

That web UI comes with elrio, even on your laptop. And because elrio also
runs the steps and manages the machines, you can follow a failed sample
all the way down to the worker. Did the script exit with an error? Did it
run out of memory? Did AWS take the machine back?

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/failed-step-dark.png">
  <img width="720" src="docs/images/failed-step-light.png" alt="The page of a failed step for the sample kidney_2: its peak memory, the error that its two read files hold different numbers of reads, and its log.">
</picture>

A coding agent gets the benefit of that integration too. Ask it to
investigate the failed sample and it can read the step's log and memory
measurements alongside the code it's helping you change. It can link you
to the same evidence in your browser. When you're ready to test the fix,
elrio can tell you which work you'd have to repeat.

elrio is early in development. See [what we've tested](docs/status.md) and
[what's still missing](#what-it-cant-do-yet).

## Try it

You need Git, Docker and a Mac or an x86-64 Linux computer. This example runs
entirely on your laptop. You don't need an AWS account. elrio uses Docker for
the steps and for a small Postgres database that keeps your run history.

Install elrio:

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

### Open the run in your browser

To see the results, start the web UI with `elrio serve` and open
http://127.0.0.1:8080. In the run, open the `report` step. Two genes changed,
GENE003 up and GENE007 down, which is what the made-up data was built to show.

The [web UI](docs/running.md#in-a-browser) also shows the files between steps
and how much memory each step used. To start runs from the browser as well,
use `elrio serve --allow-launch` when you start the server.

## Test a change on your laptop

Running `expression` by name uses the copy you saved as version 1.0.
Running the folder tests your working copy as a draft. You can try as many
changes as you like without changing version 1.0.

In `examples/expression/scripts/compare_groups.R`, change the plot color from
`firebrick` to `navy`. Ask which results the draft
could reuse from the first run.

```
$ elrio plan ./examples/expression --reuse-from EXPRESSION-1
  check_reads[ctrl_1]  reused
  …
  compare_groups       to run: its input script changed
  report               to run, unless compare_groups's output comes out the same
6 reused, 2 to run
```

Run the draft and compare the files. Use the run IDs elrio printed if yours
differ.

```sh
elrio run ./examples/expression --reuse-from EXPRESSION-1
elrio compare EXPRESSION-1 EXPRESSION-DRAFT-1
```

Look for a changed plot and an unchanged table of differential expression results.

Without `--reuse-from`, elrio runs every step, even if nothing changed. Some
tools give slightly different results each time, so whether an old result is
good enough is your decision. When you do reuse one, the new run records which
run it came from.

## Develop a pipeline with an AI agent

Suppose the draft fails after you edit the R script. Ask a
[connected coding agent](docs/running.md#with-an-ai-agent):

> Why did compare_groups fail in EXPRESSION-DRAFT-1? Show me the log and
> check memory use before suggesting a change to the script.

Through elrio's MCP interface, the agent can look up the failed step, read
its log and check its resource measurements. You don't have to collect logs
from a worker or explain which script ran. Open the link it gives you in the
web UI to check its diagnosis. A coding agent with access to your working
copy can then edit the script and check the pipeline against the
[JSON schema](schema/spec.schema.json).

elrio asks for approval when an agent requests a run through MCP. Keep your
agent's terminal prompts on too. Shell commands have separate permissions.

## Share the pipeline on AWS

If your team already has a server, you can use it for the next step.
Otherwise, the [AWS guide](deploy/aws/README.md) covers setup and costs.
The server keeps a shared run history and stores files in S3. Independent
steps can run on different workers, so several samples can run at once.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/runs-dark.png">
  <img width="720" src="docs/images/runs-light.png" alt="The list of runs in the web UI, with filters for status, pipeline, project, sign-off, person and date. One run is going on, one failed, and one was accepted.">
</picture>

### Publish the revision you tested

Commit the change and push it to a Git repository the server can read.
Suppose you've tagged that commit `expression-v1.1` in your team's pipelines repository.
An admin can add it on the Pipelines page or from a terminal. Substitute
your server address and repository below.

```sh
elrio login https://elrio.example.com
elrio pipelines add expression github.com/your-lab/pipelines//examples/expression@expression-v1.1 \
  --version 1.1 --api https://elrio.example.com
```

**Logging in leaves local commands local.** Here `--api` tells the server
to fetch the pipeline from Git. Your laptop's catalog, runs and files
stay on your laptop. This example includes its test data. For your own
pipeline, check the [shared server rules](docs/running.md#what-a-pipeline-may-do-on-a-shared-server)
and put large inputs in S3.

Open the server's web UI and start a run of version 1.1 with the same six
samples. Check the report against your local draft. The first version added
to a server becomes the default. If the team already uses 1.0, you can test
1.1 before [changing the default](docs/writing-pipelines.md#give-it-to-other-people).

### Take a problem back to your laptop

If a colleague reports a problem, open their run in the shared web UI.
Check which version ran and read the failing step's log. Check out the
corresponding Git revision locally and run the folder with a small example
that reproduces the problem. Use local run IDs for comparisons. When the fix
works, publish a new version. The old version stays available for earlier runs.

## Why describe a pipeline in JSON?

Suppose you change the color of a plot. You know you shouldn't have to
process every sample again. How does elrio know?

The pipeline file tells elrio which files each step reads and writes.
It can draw the graph before a run starts and show you how far a change
could travel. If a step produces the same files as before, the next step
may be able to reuse its old results too.

You can write the file yourself or ask a coding agent to draft it. Both
can check it against the [schema](schema/spec.schema.json). The trade-off
is that JSON gets verbose and has no comments. We keep the analysis itself
in ordinary scripts. [Write a pipeline](docs/writing-pipelines.md) walks
through a complete example.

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
