# Find your results

A run's page has every file the run made. This page shows how to open one, download it
and find out how it was made.

## Open a result

Open the run and look under **End results**. These are the files at the end of the
pipeline, such as a table of genes or a report. Click one to see it. Tables, pictures and
web reports open in the page. For other files, such as a PDF, press **Download**.

A long table shows its first 1,000 rows. Download it to see the rest.

Files that a step made for the next one, such as trimmed reads, are under the **Results**
tab. Search them by name or step, or press **Step** to see only the files of the steps you
choose. Press a column's heading to order them, such as **Size** to find the largest.

If a report has blank parts, it is trying to load something from the internet. elrio
blocks that, because a report can contain code that sends your data elsewhere. Download
the report to see all of it.

The block isn't complete in Firefox, Safari, and versions of Chrome and Edge before 152.
There, a report written to do harm could still send out what is in the report itself. It
can't reach your login or your other files.

## Find out how a file was made

Below each file is **Where it came from**: the step and run that made it, the step's
settings, its software, and its inputs. If the step runs once for each row of [a table that
an earlier step made](repeat-a-step.md#for-each-thing-that-an-earlier-step-finds), that
table is there too. Click an input or the table to go one step further back, until you reach
the files you started with.

The run's **Inputs** tab has the same for the whole run: the samplesheet, every input, and
the version of the pipeline.

## See if two runs agree

On a run's page, press **⋯**, then **Compare with another run**. For each step, the next
page says whether the two runs made the same files. If they differ, it says what changed,
such as a script or a setting, and links to both files.

elrio can say that two files differ. It can't say by how much, so look at both before you
decide that it matters. Some tools never give exactly the same answer twice: salmon gave
slightly different counts for 4,066 of 114,672 genes when we ran it again on the same data.
[We tested the common tools](../examples/determinism-survey/README.md).

## From a terminal

`elrio compare` does the same as the page above. Here, the second run changed one setting,
called `mode`:

```console
$ elrio pipelines new toy
added pipeline toy, code TOY: its runs are TOY-1, TOY-2, …, and its draft runs TOY-DRAFT-1, …
$ elrio run spec.json
run TOY-DRAFT-1  plan 9e9b882c…
  count                committed  executed
  repeat               committed  executed
  transform            committed  executed
Succeeded
$ sed -i.bak 's/"upper"/"lower"/' spec.json
$ elrio run spec.json
run TOY-DRAFT-2  plan 56638786…
  count                committed  executed
  repeat               committed  executed
  transform            committed  executed
Succeeded
$ elrio compare TOY-DRAFT-1 TOY-DRAFT-2
compare …  …
  count                differs: its input src changed
  repeat               same
  transform            differs: its param mode changed (upper → lower)
```

Every file has a fingerprint, a 64-character code that you find at the top of its page.
With it you can save the file, or ask how it was made:

```sh
elrio cat <fingerprint> > genes.tsv
elrio provenance <fingerprint> --recursive
```

There is no command yet to [save all the results of a run as a
folder](https://github.com/elrio-io/elrio/issues/106).
