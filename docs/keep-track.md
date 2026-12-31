# Keep track of your runs

Say `RNASEQ-14` failed, `RNASEQ-15` used the wrong annotation, and `RNASEQ-16` is right. In
six months, nobody remembers which was which. This page shows how to group runs and mark
the one to use.

Every run keeps its name for good. `RNASEQ-16` never means another run, so you can write
it in a report or a lab notebook.

## Group them

- A **project** holds all the runs of one piece of work, such as "Tumor atlas".
- An **analysis**, inside a project, holds the runs that tried to answer one question,
  such as "Batch 3 quantification". The three runs above belong in one analysis.

In the browser, open **Projects** and add a project. Then open it and add an analysis under
its **Analyses** tab. You choose both when you start a run. To add a run later, open it,
press **⋯** and choose **Edit details**.

## Say which run to use

Open a run that is in an analysis, press **Sign off**, and choose one:

| Verdict | Meaning |
|---|---|
| **Accepted** | These are the results to use. The run must have succeeded |
| **Rejected** | Don't use these results. You can add a reason |
| **Superseded** | Use another run's results, which you name |

The project's **Analyses** tab then shows the accepted run of each analysis, so a colleague
doesn't have to ask. The run's **History** tab keeps every verdict, with who gave it and
when, even if you change it later.

An AI agent can't sign off a run. A verdict means that a person stands behind it.

## Find an old run

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="images/runs-dark.png">
  <img src="images/runs-light.png" alt="The Runs page: a table of runs, with a search box and filters above it" width="720">
</picture>

The **Runs** page shows the newest 50 runs, and **Next** below them leads to older ones.

- Search by name or title, or narrow the list by status, pipeline, project, sign-off, person
  or date. The filters look through every run, and you can use several together: last month's
  failed runs of one pipeline take three of them.
- Press a column's heading to order the list by it.
- **Columns**, above the table, chooses what the table shows. Your browser remembers it.

The page's address holds the filters and the order, so you can bookmark a list or send it to a
colleague.

## Move several runs to a project

Tick the runs on the **Runs** page, press **Move to a project** and choose one. A run that is in an analysis stays
where it is, because all runs of an analysis are in its project. Move the analysis instead.

If you change a filter, the ticks go away, so you never move a run that the list no longer
shows. Tick exactly two runs to compare them.

## From a terminal

```console
$ elrio pipelines add count ./pipelines/count --version 1.0
added pipeline count, code COUNT: its runs are COUNT-1, COUNT-2, …, and its draft runs COUNT-DRAFT-1, …
added count 1.0 (the default) from the folder …
$ elrio projects add "Tumor atlas" --key ATLAS
Added project ATLAS, Tumor atlas.
$ elrio analyses add "Batch 3 quantification" --project ATLAS
Added analysis 1, Batch 3 quantification, in project ATLAS.
$ elrio run count --samplesheet data/samples.csv --header data/words.txt --analysis 1 --title "First try"
run COUNT-1  plan …
  count[first]         committed  executed
  count[second]        committed  executed
  report               committed  executed
Succeeded
$ elrio runs sign-off COUNT-1 --accept
COUNT-1 is accepted in analysis 1, Batch 3 quantification.
$ elrio runs --project ATLAS
COUNT-1    succeeded …  3/3 done  count  "First try"
```

To put a run in an analysis later, use `elrio runs file COUNT-1 --analysis 1`.
