# elrio

elrio is an open-source workflow engine for bioinformatics. Write your steps in
Python, R or whatever you use, and list them in a [JSON file](examples/expression/pipeline.json).
We're building elrio for two things.

- **From a laptop to a team on AWS.** Test a pipeline on your laptop with
  Docker. Publish the same pipeline to a shared server in your AWS account.
  Your colleagues can start runs in the built-in web UI while elrio starts
  worker machines as work arrives and shuts them down when they're idle.
- **Production-grade omics pipelines.** We want teams to be able to rely on
  their pipelines even when machines fail. Today a run can survive losing a
  worker. If the server itself stops, you [resume the run yourself](#what-it-cant-do-yet).

The web UI works on your laptop too. Start a run in the terminal and you can
open it in your browser, read a step's log or trace a result back to the
script and software that made it. A connected AI agent can read the same
records and link you straight to the evidence for a suggested fix.

elrio is new. See [what we've tested](docs/status.md). It's free under the
[Apache 2.0 licence](LICENSE).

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

In `examples/expression/scripts/compare_groups.R`, change the plot colour from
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

### Publish the revision you tested

Commit the change and push it to a Git repository the server can read.
Suppose you've tagged that commit `expression-v1.1` in your team's fork.
An admin can add it on the Pipelines page or from a terminal. Substitute
your server address and repository below.

```sh
elrio login https://elrio.example.com
elrio pipelines add expression github.com/your-lab/elrio//examples/expression@expression-v1.1 \
  --version 1.1 --api https://elrio.example.com
```

**Logging in leaves local commands local.** Here `--api` tells the server
to fetch the pipeline from Git. Your laptop's catalogue, runs and files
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

## Why elrio?

Small biotech teams often look after their own pipelines. When a step fails,
the person who wrote it needs to know whether the script failed, the machine
ran out of memory or AWS took the worker away. elrio manages the workers and
runs the steps, so it can report what happened in the same place you inspect
the results.

The web UI also helps the person starting the run. It can build a samplesheet
from a folder of FASTQ files and check for missing files before work starts.
elrio copies inputs into its own storage before a step uses them. Container
steps run without network access, so they don't depend on a download site
being available halfway through a run.

The [pipeline file](docs/writing-pipelines.md) describes how steps fit
together. elrio can read it before running anything, draw the graph and
tell you what an edit will rerun. You keep your scripts, though you'll need
to describe the steps again if you're moving from another workflow engine.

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
