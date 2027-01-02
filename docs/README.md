# What elrio is

elrio is an open-source workflow engine for bioinformatics. You develop a pipeline on your
laptop, run it at scale on AWS, and give your team a web UI to run it themselves.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/run-dark.png">
  <img width="720" src="images/run-light.png" alt="A finished RNA-seq run in the web UI: a graph of its steps, each marked as done, and beside it the eight samples of the salmon step with their times and memory.">
</picture>

The samples in this picture are made up, and small stand-in programs take the place of the real
tools. To try elrio on your own computer, [run your first pipeline](first-pipeline.md). It takes
about ten minutes.

## Why we built it

Writing a pipeline is only part of the work. Your scripts trim, align and count, and a
workflow engine runs them in the right order. Then the rest begins:

- **You need somewhere to run it.** Forty samples don't fit on a laptop, so somebody sets up
  machines in the cloud and looks after them.
- **Other scientists need to use it.** They ask you to start every run, or somebody builds them
  a web UI.
- **It fails, and you have to find out why.** The reason may be in the script, in a sample, or in
  a machine that ran out of memory. Each has its own logs, in a different place.
- **Someone asks where a figure came from.** Six months later, you need the exact inputs, scripts
  and software.

Most workflow engines leave much of that to you. The person who started elrio had built a web
UI around one several times, for different teams, and each team needed much the same. So
elrio puts all of it in one program.

## What you get

- **The same pipeline on your laptop and on AWS.** You test it locally with Docker. On AWS,
  elrio starts machines in your own account when there is work, and stops them afterwards. If
  every step has a container, you don't rewrite anything.
- **A web UI for the people who use the results.** They prepare a samplesheet, start a run,
  follow it and open the report, without a terminal.
- **One place to see what went wrong.** elrio runs both the steps and the machines, so it can tell
  a script's error from a lack of memory or a machine that AWS took away. After you fix it, you
  carry on from the steps that finished.
- **A record of how each file was made.** For any result, you can look up the inputs, settings,
  script and software that produced it.
- **Help from an AI agent.** An agent such as Claude Code can write a pipeline, test a change and
  look into a failure, because it sees the same logs and records as you. It asks you before it
  starts a run.

You keep your scripts, in Python, R or whatever you already use. A [JSON
file](pipeline-json.md) says how they fit together, so there is no new programming language to
learn.

elrio is free, and everything stays on your computer or in your AWS account. [Why elrio works
this way](why.md) explains our choices, and what each one costs.

## Is it for you?

elrio fits a small team that writes its own pipelines and wants other people to run them.

It is new, and some things may rule it out today:

- It can't run Nextflow, Snakemake or WDL pipelines. You would have to rewrite them.
- There are only two ready-made pipelines for real data. One [counts genes in RNA-seq
  samples](https://github.com/elrio-io/pipelines/blob/main/rnaseq/README.md), and the other [finds
  those that differ between groups](https://github.com/elrio-io/pipelines/blob/main/compare_groups/README.md).
- AWS is the only cloud, and it doesn't run on a university cluster.
- Nobody outside the project has reviewed its security.

[What works, and what doesn't yet](status.md) has the full list, and says how each thing
was tested.

## Coming from Nextflow

| In Nextflow | In elrio |
|---|---|
| A process | A step |
| A channel | An input that names another step's output |
| `main.nf` | `pipeline.json`, with your scripts as separate files |
| The work folder and `publishDir` | Every result is kept, and you open or download it from the run's page |
| `-resume` | `--resume`, with the name of the run to carry on from |
| Queue settings and executors | None. elrio starts and stops its own machines on AWS |
| Seqera Platform | The web UI that comes with elrio |

Nextflow also does things that elrio doesn't. It runs on clusters and on other clouds, and
nf-core has more than a hundred reviewed pipelines for it.

## Where to start

- To try it, [run your first pipeline](first-pipeline.md). It takes about ten minutes.
- To count genes in RNA-seq samples, [use the ready-made
  pipeline](https://github.com/elrio-io/pipelines/blob/main/rnaseq/README.md). To find the genes that
  differ between groups, [use the one that follows it](https://github.com/elrio-io/pipelines/blob/main/compare_groups/README.md).
- If your team already has elrio, [start a run in the browser](run-in-browser.md).
- If you have scripts that work, [turn them into a pipeline](write-a-pipeline.md).
