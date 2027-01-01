# Start a run from a terminal

This page shows how to run a pipeline on your own files, check them first, and follow the
run. You need elrio on your computer and a pipeline that has been added to it, such as
`expression` from [Run your first pipeline](first-pipeline.md).

## See what a pipeline needs

```sh
elrio pipelines                  # the pipelines you can run
elrio run expression --help      # the files and settings of one of them
```

The end of the help lists an option for each file. The samplesheet is
`--samplesheet`, unless the pipeline has more than one table. Then each has an option with
its own name, such as `--samples` and `--chromosomes`.

Some pipelines have settings, which the help lists too. To change one, add it with its value,
such as `--min-length 30` or `--trim no`. The others keep their defaults.

## Give it your files

```sh
elrio run rnaseq --samplesheet samples.csv --genome genome.fa --gtf genes.gtf
```

`rnaseq` stands for a pipeline of your own here. Each file can be on your computer or in
S3, such as `s3://lab-data/batch-3/samples.csv`. For S3, elrio uses the login that your
AWS command line has. It can't read `https://` links, so download those files first.

elrio runs four pieces of work at once on your computer. To change that, add `--jobs 8`.

## Check first

`elrio plan` takes the same options as `elrio run`, and starts nothing:

```sh
elrio plan rnaseq --samplesheet samples.csv --genome genome.fa --gtf genes.gtf
```

It looks for missing and empty files, a file listed twice, and a sample without its second
read file. It tells you every problem at once. `elrio run` makes the same checks before it
starts.

If all is well, it prints one long code. That code stands for the exact inputs, settings
and software. If a colleague gets the same code, their run does the same thing as yours.

## Follow it

In another terminal:

```sh
elrio watch                          # every step, live, with its memory
elrio logs check_reads[ctrl_1] -f    # what one step prints, as it prints it
elrio status                         # where the run is now, and what failed
```

These show your latest run. For another one, use `elrio watch RNASEQ-14`, or add
`--run RNASEQ-14` to `logs` and `status`.

If your shell complains about the square brackets, put the step in quotes:
`'check_reads[ctrl_1]'`.

## Stop it

Press Ctrl-C in the terminal where the run is going. The steps that finished are kept.

The run also stops if that computer shuts down. You can carry on from where it was:

```sh
elrio run rnaseq --samplesheet samples.csv --genome genome.fa --gtf genes.gtf \
  --resume RNASEQ-14
```

If the computer only went to sleep, the run may carry on when it wakes. Look at it with
`elrio status` before you start another.

## Reuse earlier work

Without one of these options, every run does all its steps.

| Option | What it does |
|---|---|
| `--resume RNASEQ-14` | Carries on from a run that failed or was stopped |
| `--reuse-from RNASEQ-14` | Keeps what it can from any run |
| `--rerun salmon` | With either of those: runs this step again anyway |
| `--reuse-only salmon` | With either of those: keeps this step and runs all others |

A step is kept only if its input files, settings and software are the same as before. You
may change its memory or CPUs. Put `elrio plan` in place of `elrio run` to see what would
be kept. If a setting differs from the earlier run, elrio says so first.

## Look at runs on a shared server

If your team shares an elrio, your terminal can show what is on it. Sign in once, then name
the server:

```sh
elrio login https://elrio.example.com
export ELRIO_API=https://elrio.example.com
elrio runs                                    # the runs that you may see there
elrio watch RNASEQ-14
elrio logs star[ctrl_1] --run RNASEQ-14 -f
elrio cat <fingerprint> > counts.tsv          # a file, by its fingerprint
elrio export RNASEQ-14                        # its results, as a folder on your computer
```

You see the same runs as in the web UI, and you need no database password and no AWS
access. `elrio status`, `compare`, `provenance`, `pipelines`, `builds`, `projects`,
`analyses` and `accounts` go to the server too. To send only one command there, leave out the
`export` and add `--api https://elrio.example.com` to it.

**From a terminal you can only look.** To start a run, sign one off or change anything else on
the server, use the browser. An AI agent on your computer could use your login too, and the
history would then say that you did it. While `ELRIO_API` is set, a command that changes
something, such as `elrio run`, stops and says so. Only `elrio pipelines add` works, and it
waits until you approve it in the browser.

To work on your own computer again, run `unset ELRIO_API`.

`elrio pipelines history` can't read a server's history yet. The pipeline's page has its
versions.

## Where your files are kept

elrio copies the inputs and keeps every result in `.elrio`, in your home folder. To use
another disk, set `ELRIO_STORE` to a folder there. To use S3, set `ELRIO_CAS`:

```sh
export ELRIO_CAS=s3://your-bucket/elrio
```

If you already have runs on your computer, elrio stops and asks you to run
`elrio store copy-to-s3` first.

elrio deletes nothing by itself, so this folder keeps growing. To make room, [clean up runs
that you are done with](free-space.md).
