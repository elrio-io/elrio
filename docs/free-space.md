# Free up storage

Most of what a run stores is files that one step makes for the next, such as trimmed reads
and alignments. Once the run has succeeded, you rarely need them. This page shows how to
delete them and keep the results. It takes a minute, and you need a run that succeeded.

elrio deletes nothing unless you ask it to.

## Clean up one run

In the browser, open the run, press **⋯** and choose **Clean up this run**. It lists what it
would delete, with sizes. Press **Delete these files** to go on.

In a terminal:

```console
$ elrio pipelines new toy
added pipeline toy, code TOY: its runs are TOY-1, TOY-2, …, and its draft runs TOY-DRAFT-1, …
$ elrio run spec.json
run TOY-DRAFT-1  plan …
  count                committed  executed
  repeat               committed  executed
  transform            committed  executed
Succeeded
$ elrio runs clean-up TOY-DRAFT-1 --yes
Cleaning up TOY-DRAFT-1 deletes 3 files (119 bytes):
  repeat.out                1 file (51 bytes)
  transform.out             1 file (51 bytes)
  its copies of its inputs  1 file (17 bytes)
That frees 102 bytes: other runs or elrio's imported files share the rest.
Its results, history and logs stay. A later run that reuses TOY-DRAFT-1 runs these steps again.
The files are deleted from this computer at once, and can't be got back.
TOY-DRAFT-1 is cleaned up: 3 files (119 bytes) deleted.
```

Without `--yes`, it asks before it deletes anything.

An AI agent can ask for a cleanup too, and a person has to say yes.

## What stays, and what goes

| Stays | Goes |
|---|---|
| The end results, which no step of the run read | The files that a step made and a later one read. A folder goes as a whole |
| Files that the pipeline [marks as results](#keep-a-file-that-a-later-step-reads) | The run's own copies of its inputs. The ones elrio imported stay |
| The logs, and the run's history | |
| The name, size and fingerprint of every deleted file, and how it was made | |

If a later step reads only one file of a folder, the others in it go too, such as a log that
an aligner wrote beside its alignments. elrio says so before it deletes anything. To keep the
folder, mark it as a result.

- **On your own computer,** the files are gone at once.
- **On AWS,** whoever looks after the install can [get them back for 7
  days](look-after-aws.md#get-a-deleted-file-back). You pay for them until then.

A cleaned-up run can still be used for [reuse](run-from-terminal.md), but the steps whose
files are gone run again. elrio says which ones before it starts. A run that already reused
them has its own copies, and keeps them.

elrio refuses to clean up a run that failed or was stopped, because you may want to resume it
from those files. It also refuses while a run that reuses it
is going, or is [interrupted](failed-runs.md#the-run-says-interrupted) and may still go on.

## Keep a file that a later step reads

Some files are both a result and the input of a later step, such as the counts that a report
is made from. Mark them in `pipeline.json`, so that a cleanup keeps them:

```json
"outputs": { "counts": { "path": "counts.tsv", "result": true } }
```

They are then listed under **End results** too. The mark doesn't change the step's
fingerprint, so earlier results can still be reused.

## Clean up a project's runs by themselves

An admin can have every run of a project cleaned up some days after it succeeds. In the
browser, open the project's **Storage** tab. In a terminal:

```console
$ elrio projects add "Tumor atlas" --key ATLAS
Added project ATLAS, Tumor atlas.
$ elrio projects clean-up ATLAS --after-days 30
ATLAS's runs are cleaned up 30 days after they succeed, while `elrio serve --allow-launch` runs. Accepted runs stay as they are, and so do those of a pipeline that marks no output as a result.
$ elrio projects clean-up ATLAS --never
ATLAS's runs are cleaned up only by hand, with `elrio runs clean-up`.
```

- Runs that were [accepted](keep-track.md#say-which-run-to-use) are left alone. You can still
  clean one up by hand.
- A pipeline must mark at least one output as a result. Otherwise elrio can't know whether
  its author thought about what to keep, and leaves its runs alone.
- For runs that succeeded earlier, the days count from when you turn this on, or from when
  the run, or its analysis, was moved to the project. So you have time to undo a mistake.
- Runs in no project are never cleaned up by themselves.
