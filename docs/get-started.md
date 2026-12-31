# Get started

This guide takes one small pipeline from your laptop to a server that your team
shares. You change a script and test it, ask an AI agent about a failure, and
publish the result.

Only the last part needs a server. The rest runs on your laptop.

## Run the example

Follow [Try it](../README.md#try-it) in the README, which installs elrio and runs
the example.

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

## Open the run in your browser

To see the results, start the web UI with `elrio serve` and open
http://127.0.0.1:8080. In the run, open the `report` step. Two genes changed,
GENE003 up and GENE007 down, which is what the made-up data was built to show.

The [web UI](running.md#in-a-browser) also shows the files between steps
and how much memory each step used. To start runs from the browser as well,
use `elrio serve --allow-launch` when you start the server.

## Test a change on your laptop

Work in the `elrio` folder that you cloned. Running `expression` by name uses
the copy you saved as version 1.0. Running the folder tests your working copy
as a draft. You can try as many changes as you like without changing version 1.0.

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
[connected coding agent](running.md#with-an-ai-agent):

> Why did compare_groups fail in EXPRESSION-DRAFT-1? Show me the log and
> check memory use before suggesting a change to the script.

Through elrio's MCP interface, the agent can look up the failed step, read
its log and check its resource measurements. You don't have to collect logs
from a worker or explain which script ran. Open the link it gives you in the
web UI to check its diagnosis. A coding agent with access to your working
copy can then edit the script and check the pipeline against the
[JSON schema](../schema/spec.schema.json).

elrio asks for approval when an agent requests a run through MCP. Keep your
agent's terminal prompts on too. Shell commands have separate permissions.

## Share the pipeline on AWS

If your team already has a server, you can use it for the next step.
Otherwise, the [AWS guide](../deploy/aws/README.md) covers setup and costs.
The server keeps a shared run history and stores files in S3. Independent
steps can run on different workers, so several samples can run at once.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/runs-dark.png">
  <img width="720" src="images/runs-light.png" alt="The list of runs in the web UI, with filters for status, pipeline, project, sign-off, person and date. One run is going on, one failed, and one was accepted.">
</picture>

The samples in this picture are made up, and small stand-in programs take the
place of the real tools.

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
pipeline, check the [shared server rules](running.md#what-a-pipeline-may-do-on-a-shared-server)
and put large inputs in S3.

Open the server's web UI and start a run of version 1.1 with the same six
samples. Check the report against your local draft. The first version added
to a server becomes the default. If the team already uses 1.0, you can test
1.1 before [changing the default](writing-pipelines.md#give-it-to-other-people).

### Take a problem back to your laptop

If a colleague reports a problem, open their run in the shared web UI.
Check which version ran and read the failing step's log. Check out the
corresponding Git revision locally and run the folder with a small example
that reproduces the problem. Use local run IDs for comparisons. When the fix
works, publish a new version. The old version stays available for earlier runs.

## Where to go next

- [Write a pipeline](writing-pipelines.md) explains the pipeline file, so that you
  can make one from your own scripts.
- [Run and follow pipelines](running.md) covers the terminal, the web UI, agents and
  shared servers in full.
