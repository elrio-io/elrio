# Find your results

A run's page has every file the run made. This page shows how to open one, download it
and find out how it was made.

## Open a result

Open the run and look under **End results**. These are the files at the end of the
pipeline, such as a table of genes or a report. Click one to see it. Tables, pictures and
web reports open in the page. For other files, such as a PDF, press **Download**.

A long table shows its first 1,000 rows. Download it to see the rest.

Files that a step made for the next one, such as trimmed reads, are under the **Results**
tab. If the run was [cleaned up](free-space.md), only their names and sizes are left. Search them by name or step, or press **Step** to see only the files of the steps you
choose. Press a column's heading to order them, such as **Size** to find the largest.

If a report has blank parts, it is trying to load something from the internet. elrio
blocks that, because a report can contain code that sends your data elsewhere. Download
the report to see all of it.

The block isn't complete in Firefox, Safari, and versions of Chrome and Edge before 152.
There, a report written to do harm could still send out what is in the report itself. It
can't reach your login or your other files.

## Save all the results as a folder

In a terminal, name the run:

```console
$ elrio pipelines new toy
added pipeline toy, code TOY: its runs are TOY-1, TOY-2, …, and its draft runs TOY-DRAFT-1, …
$ elrio run spec.json
run TOY-DRAFT-1  plan 9e9b882c…
  count                committed  executed
  repeat               committed  executed
  transform            committed  executed
Succeeded
$ elrio export TOY-DRAFT-1
Saved 1 file (7 bytes) of TOY-DRAFT-1 in …/TOY-DRAFT-1
$ find TOY-DRAFT-1 -type f
TOY-DRAFT-1/count/counts.txt
```

The folder has the run's end results, in a folder for each step. A step that ran once per
sample has a folder for each sample in it, such as `quant/ctrl_1/quant.sf`. They are
ordinary copies, so you can change or delete them, and elrio still has its own.

The folder appears once every file is in it and has been checked against its
[fingerprint](#from-a-terminal). If something goes wrong on the way, there is no folder, so
one that you find is never half full. If the computer loses power or you close the terminal
on the way, a folder with `unfinished` in its name can stay behind. Delete it.

- To choose the folder, name it: `elrio export RNASEQ-14 ~/batch-3`. It must not exist yet.
- If the run is on your team's server, [sign in to it
  first](run-from-terminal.md#look-at-runs-on-a-shared-server).
- To save the files between steps too, such as trimmed reads, add `--all`. That doesn't work
  once the run was [cleaned up](free-space.md).

A run that failed or was stopped has no complete results, so elrio doesn't save them as a
folder. Open its page for the files of the steps that finished.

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

`elrio compare` does the same as the page above. Here, a second run changes one setting of
the one above, called `mode`:

```console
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
