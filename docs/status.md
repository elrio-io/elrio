# What works, and what doesn't yet

elrio is new, and the only install anyone uses is our own test install on AWS. This
page says what works, what we have only tried in tests, and what is missing.

## What works

| | |
|---|---|
| Run a pipeline on a laptop, once per sample, lane, tumour and normal pair, or chromosome | Works on Linux. Tested on a Mac from time to time |
| Run a step once for each row of a table that an earlier step made, such as each cluster it found | Works in tests. Not tried on AWS yet |
| [Choose settings](settings.md) when you start a run, in the web UI, a terminal or through an agent | Works |
| Build containers from a list of packages | Works |
| Count genes in RNA-seq samples, with [a ready-made pipeline](https://github.com/elrio-io/pipelines/blob/main/rnaseq/README.md) | Works on small test samples, on Linux. Not tried on a Mac, nor on a whole human genome |
| Find the genes that differ between groups of samples, with [a ready-made pipeline](https://github.com/elrio-io/pipelines/blob/main/compare_groups/README.md) | Works on Linux. On nf-core's test data, up to 24 samples, it finds the same genes as nf-core. Not tried on a Mac or on AWS |
| Reuse results from a run you name, and resume a failed one | Works |
| Trace a file back to its inputs, and compare two runs | Works |
| Save a run's results as a folder | Works |
| A web UI for starting, following and stopping runs | Works |
| Agents, through Claude Code, Claude Desktop or any other MCP client | Works |
| Projects, analyses and sign-off | Works |
| Sign-in through a company's account, and three roles | Works |
| Look at a shared server's runs, logs and files from your own terminal, with only a login | Works |
| Files in S3 | Works |
| [Choose files from your team's own S3 buckets](your-buckets.md) on a shared server, each open only to the projects you name | Works in tests, with an imitation of S3 that checks who asks. Not tried on AWS yet |
| A run on worker machines goes on after the server machine restarts | Works in tests. Not tried on AWS yet |
| Install, upgrade and take down on AWS | Upgrades are used on our own install. Setting up from nothing with `elrio cloud up`, and `elrio cloud down`, have only been tested without AWS |
| [Delete the files between a run's steps](free-space.md), by hand or some days after it succeeds | Works in tests, with files on one computer and on an imitation of S3. Not tried on AWS yet, nor that AWS removes those files for good after 7 days |
| Let a new internet address reach elrio on AWS, with `elrio cloud allow` | Built, and tested without AWS. Not tried on AWS yet |
| Open elrio on AWS to everyone who signs in with an authenticator app, with `--allow-from anywhere` | Built, and tested without AWS. Not tried on AWS yet. A lost authenticator app is reset with an AWS command, not in elrio |
| Get deleted files back on AWS, for 90 days | Built, and tried on an imitation of S3. Not tried on AWS yet, nor is the database's protection against being deleted |
| Many machines on AWS | Works. On our own install, on 27 December 2026, a machine that failed was replaced during a run, and a small run ended while a big one was still going. A run also carried on when the database restarted. A machine's limits of 24 hours and 3 days, and replacing one that freezes, have only been tested without AWS |

"Works" means that automated tests cover it. They run on Linux before every change is
merged, with real containers, a real Postgres and an imitation of S3.

## How we checked the science

- **RNA-seq at full size.** We compared gene counts for 8 human samples with the ones
  nf-core publishes. Between 86% and 95% of genes were identical, and 99.9% were within
  one read. [How we did it](../deploy/aws/runs/rnaseq-nfcore/README.md).
- **RNA-seq with known answers.** The [ready-made RNA-seq pipeline](https://github.com/elrio-io/pipelines) is tested on
  small samples made from known amounts of each gene. At least 95% of the genes with 50
  reads or more must be within 5% of the truth.
- **Two small pipelines with known answers.** The
  [expression](../examples/expression/README.md) example has two genes that change, and
  the [variants](../examples/variants/README.md) example has three mutations. A test
  runs each pipeline and checks that it finds those and nothing else.
- **Whether tools repeat exactly.** [We ran common
  tools](../examples/determinism-survey/README.md) again on the same machine and on
  two others, to see which give the same bytes.

## Limits you may run into

- The choices of a setting are written in the pipeline file. They can't come from your own
  database or another service yet. That is [issue 268](https://github.com/elrio-io/elrio/issues/268).
- You write the pipeline file yourself, or ask an AI agent to. elrio can't read
  Nextflow, Snakemake or WDL.
- A run whose steps run on your own computer stops if the computer does. Steps that
  finished are kept, and you [resume the run](run-from-terminal.md#stop-it) yourself. Only a
  run on worker machines goes on by itself.
- A pipeline can't run a step again and again until a check passes. That is
  [an idea for later](https://github.com/elrio-io/elrio/issues/237).
- AWS is the only cloud, and S3 the only remote storage. Other clouds are
  [planned](https://github.com/elrio-io/elrio/issues/71).
- elrio can't read a bucket that is encrypted with a KMS key of your own.
- There is no ready-made program for ARM Linux.
- In the browser, results are downloaded one file at a time. From a terminal, you can save them
  all as [a folder](results.md#save-all-the-results-as-a-folder).
- You can delete the files between a run's steps, but not a whole run or the inputs that elrio
  imported, so storage still grows.
- `elrio compare` says that two files differ, and not by how much.
- From a terminal you can look at a shared server, and add a pipeline version after a
  click in the browser. Anything else that changes something there is done in the browser
  or through an agent.
- You can't yet change what a role or an agent is allowed to do.
- The database's tables and the file formats may still change. An upgrade carries your
  data over.
- Nobody outside the project has reviewed its security.

## Windows

elrio should work in WSL2, the Linux that comes with Windows, but nobody has tried it.
Install WSL2 and Docker Desktop, switch on Docker's WSL integration, and follow the Linux
steps inside it. Keep your data in Linux's own folders, because reading files under `/mnt/c`
is slow. If you try it, [tell us how it went](https://github.com/elrio-io/elrio/issues).

## Not built yet

[Issue 70](https://github.com/elrio-io/elrio/issues/70) lists what we are building next,
in order. We keep plans there and nowhere else, because two lists soon disagree.
