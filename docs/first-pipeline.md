# Run your first pipeline

In about ten minutes, you will install elrio, run a small RNA-seq analysis on your own
computer and open its report. Most of that time is spent waiting for a download.

The analysis compares three treated samples with three controls. The data is made up: of
its 100 genes, we made GENE003 more active in the treated samples and GENE007 less
active. If everything works, the report finds those two genes and no others.

## What you need

- A Mac, or a Linux computer with an Intel or AMD processor
- [Docker](https://docs.docker.com/get-started/get-docker/), installed and running
- Git
- About 7 GB of free disk space

You don't need an AWS account. Everything stays on your computer. Nobody has tried elrio
on Windows yet; [it may work in WSL2](status.md#windows).

## 1. Install elrio

In a terminal, run:

```sh
curl -fsSL https://github.com/elrio-io/elrio/releases/latest/download/install.sh | sh
```

If it says that a folder "is not on your PATH yet", add the line it shows you to the file
it names, then open a new terminal.

Check that it worked:

```sh
elrio --version
```

You should see `elrio` and a version number.

## 2. Get the example

```sh
git clone https://github.com/elrio-io/elrio
cd elrio
```

The example is in the folder `examples/expression`. It holds the data, three scripts, and
a file called `pipeline.json` that says how the scripts fit together. That is what elrio
calls a pipeline: a list of steps, where each step runs a script and passes its files to
the next.

This pipeline has three steps:

| Step | What it does | How often it runs |
|---|---|---|
| `check_reads` | Counts the reads for each gene | Once for each of the 6 samples |
| `compare_groups` | Compares treated with control, using DESeq2 | Once |
| `report` | Writes an HTML report with the results | Once |

## 3. Add the pipeline to elrio

```sh
elrio pipelines add expression ./examples/expression --version 1.0
```

This saves a copy of the pipeline under the name `expression`. It also downloads the
software the scripts need, such as R and DESeq2. That software stays inside Docker, so
your own R and Python don't change.

The download takes a few minutes and prints a lot of text. It has finished when the last
line starts with `image for compare_groups`. An image holds the software of one step, ready
to run. You only wait for this once.

## 4. Run it

```sh
elrio run expression
```

After about ten seconds you should see this:

```
run EXPRESSION-1  plan 64458e85…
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

`EXPRESSION-1` is the name of this run. If you run the pipeline again, the next one is
`EXPRESSION-2`.

Each line below it is one piece of work. `check_reads` has six, with the sample's name in
brackets. `committed` means that its results are saved, and
`executed` that elrio did the work now, not in an earlier run. The code after `plan` stands
for exactly this pipeline and these files. You can ignore it.

## 5. Open the report

```sh
elrio serve
```

Leave that terminal open, and go to http://127.0.0.1:8080 in your browser. You see a list
with your one run. Click **EXPRESSION-1**.

<img width="720" src="images/first-run.png" alt="The page of the run EXPRESSION-1. Under End results is report.html, and below it the three steps, all done.">

Under **End results**, click **report.html**, and scroll down to "Genes that changed".

<img width="480" src="images/first-report.png" alt="The report's table with GENE003 and GENE007, and a volcano plot where those two genes are red and the others gray.">

The report lists GENE003 and GENE007, the two genes we changed. A log2 fold change of
2.049 means that GENE003 is about four times as active in the treated samples. For
GENE007 it is negative, because that gene is less active.

You have run a pipeline. To stop the web UI, press Ctrl-C in the terminal. Your run and
its results stay saved.

## If something goes wrong

| You see | What to do |
|---|---|
| `elrio: command not found` | Open a new terminal. If that doesn't help, do the PATH part of step 1 |
| `Docker is installed but isn't running` | Start Docker, wait until it is ready, then run the same command again |
| `Address already in use` | Another program uses port 8080. Run `elrio serve --listen 127.0.0.1:8090` and open http://127.0.0.1:8090 |

For anything else, [open an issue](https://github.com/elrio-io/elrio/issues) with the
command and what it printed.

## Next

[Change a pipeline and test it](change-a-pipeline.md) carries on from here. You edit the
R script, and learn how to repeat only the steps that your edit affects.
