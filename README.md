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

[Try it locally](#try-it) · [Develop with an AI agent](https://elrio.io/ai-agent.html) · [Run on AWS](https://elrio.io/aws.html)

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/images/run-dark.png">
  <img width="720" src="docs/images/run-light.png" alt="A finished RNA-seq run in the web UI: a graph of its steps, each marked as done, and beside it the eight samples of the salmon step with their times and memory.">
</picture>

The samples in this picture are made up, and small stand-in programs take the
place of the real tools.

## Try it

You need Git, Docker and a Mac or an x86-64 Linux computer. You don't need an
AWS account.

```sh
curl -fsSL https://github.com/elrio-io/elrio/releases/latest/download/install.sh | sh
git clone https://github.com/elrio-io/elrio && cd elrio
elrio pipelines add expression ./examples/expression --version 1.0
elrio run expression
```

This finds the genes that differ between two groups of made-up samples. Building
its containers takes a few minutes the first time, and the run about ten seconds.
To see the results, run `elrio serve` and open http://127.0.0.1:8080.

**[Run your first pipeline](https://elrio.io/first-pipeline.html)** explains each of these steps, and
what you should see. The guide after it shows how to change the pipeline.

## What it can't do yet

elrio is early in development. [Status](https://elrio.io/status.html) says what works, how we
checked it, and every limit we know of. The main ones:

- It doesn't read Nextflow, Snakemake or WDL pipelines.
- There are only two ready-made pipelines for real data: one
  [counts genes in RNA-seq samples](https://github.com/elrio-io/pipelines/blob/main/rnaseq/README.md),
  and one [finds those that differ between groups](https://github.com/elrio-io/pipelines/blob/main/compare_groups/README.md).
- A run on your own computer stops if the computer does. Finished steps are kept,
  and you resume the run yourself.
- The only cloud is AWS.
- It hasn't had an independent security review. Read [SECURITY.md](SECURITY.md)
  before you put it on the internet.

[Issue 70](https://github.com/elrio-io/elrio/issues/70) lists what we are
building next, in order.

## Read more

- [Run your first pipeline](https://elrio.io/first-pipeline.html)
- [Start a run in the browser](https://elrio.io/run-in-browser.html)
- [Turn your scripts into a pipeline](https://elrio.io/write-a-pipeline.html)
- [Set it up on AWS](https://elrio.io/aws.html)
- [Why it works this way](https://elrio.io/why.html)
- [All the docs](https://elrio.io/)

If something breaks, please [open an
issue](https://github.com/elrio-io/elrio/issues). To work on elrio itself, start
with [CONTRIBUTING.md](CONTRIBUTING.md).
