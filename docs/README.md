# What elrio is

elrio runs bioinformatics pipelines: a list of steps, such as trimming, aligning and
counting, that turn sequencing files into results. You develop a pipeline on your
laptop. The same pipeline then runs on many machines in your own AWS account, and your
colleagues start it from a web page.

It is free and open source, and everything stays on your computer or in your AWS account.

## What it does

- **It runs your scripts.** They can be in Python, R or any other language. A file called
  `pipeline.json` says which files go into each step. elrio works out the order, and runs
  steps at the same time where it can.
- **It has a web page for the people who use the results.** They can start a run, watch
  it and open the report without a terminal.
- **It says why something failed.** You see which sample stopped, the tool's own error
  and how much memory it used. After you fix it, the finished steps are kept.
- **It remembers how each file was made.** For any result you can look up the inputs,
  settings, script and software that produced it.
- **It works with AI agents.** An agent such as Claude Code can read the same logs and
  records as you, and asks you before it starts anything.

## Is it for you?

elrio fits a small team that writes its own pipelines and wants other people to run them.

It is new, and some things may rule it out today:

- It can't run Nextflow, Snakemake or WDL pipelines. You would have to rewrite them.
- There is one ready-made pipeline for real data, which [counts genes in RNA-seq
  samples](https://github.com/elrio-io/pipelines/blob/main/rnaseq/README.md).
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
| Seqera Platform | The web pages that come with elrio |

Nextflow also does things that elrio doesn't. It runs on clusters and on other clouds, and
nf-core has more than a hundred reviewed pipelines for it.

## Where to start

- To try it, [run your first pipeline](first-pipeline.md). It takes about ten minutes.
- To count genes in RNA-seq samples, [use the ready-made
  pipeline](https://github.com/elrio-io/pipelines/blob/main/rnaseq/README.md).
- If your team already has elrio, [start a run in the browser](run-in-browser.md).
- If you have scripts that work, [turn them into a pipeline](write-a-pipeline.md).
