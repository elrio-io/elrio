# Find out why a run failed

When a run fails, elrio finishes every step that doesn't depend on the problem and keeps
their results. So you find the cause, fix it, and carry on from there.

## 1. Find the cause

**In the browser,** open the run. The box at the top names the step that failed and quotes
its error. If the step runs once per sample, it names the sample too. Click the step to see
its whole log and a chart of its memory.

**In a terminal,** use these two commands. They show your latest run, unless you add
`--run RNASEQ-14`.

```sh
elrio status
elrio logs compare_groups
```

For a step that runs once per sample, give the sample too: `elrio logs 'trim[liver_3]'`.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/failed-step-dark.png">
  <img width="720" src="images/failed-step-light.png" alt="The page of a failed step for the sample kidney_2: its peak memory, the error that its two read files hold different numbers of reads, and its log.">
</picture>

## 2. Fix it

| elrio says | What it means | What to do |
|---|---|---|
| `exited with code …` and an error from the tool | The script or tool stopped | Read the last lines of the log. The problem is usually in the script or in this sample's files |
| `exited with code 1` and an empty log | Often a `grep` that found nothing, which counts as an error | If finding nothing is fine, write `grep … \|\| true` |
| `exited with code 141` | Often `sort … \| head`: `head` stopped reading early, and the tool before it was cut off | Write the sorted list to a file, then use `head` on the file |
| `ran out of memory` | The step needed more than it asked for | Raise `memory_mb` for the step in `pipeline.json` |
| `Read-only file system` | The script wrote outside its own folders | Write results to the step's outputs, and temporary files to `tmp/`. See [where a step can write](write-a-pipeline.md#where-a-step-can-read-and-write) |
| `No such file` for a file that exists | The step doesn't list that file | Add it to the step's `inputs` |
| `did not write its output …` | The script ended without making a file the pipeline promised | Compare the file name in the script with the one in `pipeline.json` |
| An input could not be copied | The file was deleted, or elrio may not read it | Put it back, or fix the access |

If AWS takes a machine away or a machine breaks, you don't have to do anything. elrio
runs the step again on another machine. It tries each step up to three times in all.

## 3. Carry on

Start the run again with the same options, and add `--resume` with the name of the failed
run:

```sh
elrio run rnaseq --samplesheet samples.csv --genome genome.fa --resume RNASEQ-14
```

The new run keeps every step that finished, as long as your fix didn't change it. To see
which ones first, put `elrio plan` in place of `elrio run`.

If you fixed the pipeline itself and saved it as a new version, name that version:
`elrio run rnaseq@1.1 …`. Otherwise you get the default, which may still be the broken one.

In the browser, **Run again** starts from the beginning. To keep the finished steps, use
the command above, or [ask an AI agent](ai-agent.md) to resume the run.

## The run succeeded, but the result looks wrong

- Check the samplesheet under the run's **Inputs** tab. Two samples in each other's groups
  give a wrong answer and no error.
- Read the logs of steps that succeeded. Tools often print a warning and go on.
- [Compare it](results.md#see-if-two-runs-agree) with a run that you trust.

If you decide that nobody should use the run, [mark it as rejected](keep-track.md#say-which-run-to-use).
