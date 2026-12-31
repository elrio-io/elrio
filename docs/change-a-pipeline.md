# Change a pipeline and test it

In this guide you change the color of a plot, run the pipeline again without repeating
the slow parts, and check that only the plot is different. It takes about five minutes.

It carries on from [Run your first pipeline](first-pipeline.md). You need the `elrio`
folder you cloned there, and the run `EXPRESSION-1`.

## 1. Edit the script

Open a terminal and go to the `elrio` folder. All the commands below are run from there.

Open `examples/expression/scripts/compare_groups.R` in any editor. Find `firebrick`, near
the end, and change it to `navy`. Save the file.

The pipeline you added as version 1.0 hasn't changed. elrio saved its own copy then, so
that an edit can't change what your colleagues run.

## 2. See what would run again

```sh
elrio plan ./examples/expression --reuse-from EXPRESSION-1
```

`plan` checks a pipeline without running it. Here you give it the folder, which has your
edit, and the earlier run whose results you would like to keep:

```
plan d11808b5…  reusing from EXPRESSION-1
  check_reads[ctrl_1]  reused
  check_reads[ctrl_2]  reused
  check_reads[ctrl_3]  reused
  check_reads[treat_1] reused
  check_reads[treat_2] reused
  check_reads[treat_3] reused
  compare_groups       to run: its input script changed
  report               to run, unless compare_groups's output comes out the same
6 reused, 2 to run
```

The six read counts don't depend on your edit, so they can be kept. The comparison has to
run again, and so does the report, which contains the plot.

## 3. Run it

```sh
elrio run ./examples/expression --reuse-from EXPRESSION-1
```

This run is called `EXPRESSION-DRAFT-1`. Runs of a folder are drafts, with numbers of
their own, because the folder can change at any time.

If you leave out `--reuse-from`, elrio runs every step again. It never reuses a result
unless you name the run it comes from.

## 4. Compare the two runs

```sh
elrio compare EXPRESSION-1 EXPRESSION-DRAFT-1
```

The output calls the two runs by long codes. Its last lines say what is different, and why:

```
  compare_groups       differs: its input script changed
  report               differs: its input plot changed
```

To see the files themselves, start `elrio serve` and open EXPRESSION-1. Press **⋯**, then
**Compare with another run**, and choose EXPRESSION-DRAFT-1. The page lists only the files
that differ, with a link to each run's copy. The plot is there. The table of genes,
`de.tsv`, isn't, because it came out the same.

## 5. Save it as a new version

```sh
elrio pipelines add expression ./examples/expression --version 1.1
elrio pipelines default expression 1.1
```

The first command saves your edit as version 1.1. The second makes it the one that
`elrio run expression` uses. Until you do that, people go on getting 1.0.

## Next

- [Find out why a run failed](failed-runs.md), for when an edit breaks something
- [Turn your scripts into a pipeline](write-a-pipeline.md), to start your own
