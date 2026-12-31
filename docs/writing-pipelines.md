# Write a pipeline

A pipeline is a folder with a `pipeline.json` file and your scripts. The JSON file
says which steps there are and which files go into each one. Your scripts do the
science, in whatever language you already use.

This page builds up
[examples/expression](../examples/expression/pipeline.json), which counts reads per
gene in six samples, compares two groups with DESeq2 and writes a report. The folder
looks like this, and the steps below are shortened from it:

```
expression/
  pipeline.json
  scripts/   check_reads.py  compare_groups.R  report.py
  envs/      python/pixi.toml  python/pixi.lock  r/pixi.toml  r/pixi.lock
  data/      samples.csv  genes.fa  *.fastq.gz
```

## Name the inputs

```json
{
  "scheme": 1,
  "pipeline": "expression",
  "description": "Finds the genes whose expression differs between two groups of samples.",
  "inputs": {
    "genes": { "path": "data/genes.fa", "description": "The genes to count, as FASTA." },
    "compare_groups": { "path": "scripts/compare_groups.R" }
  },
  "tables": {
    "samples": { "path": "data/samples.csv", "key": "sample", "files": ["fastq"] }
  }
}
```

`scheme` is the version of the format, and is always 1 for now. `pipeline` is the
pipeline's name. elrio uses it to number the runs, such as `EXPRESSION-14`.

A `description` is optional, for the pipeline, for each input and for each samplesheet.
The person who starts a run sees it in the start form, on the pipeline's own page and in
`elrio run <name> --help`, and an agent reads it too. The Pipelines page shows the
pipeline's description under its name. Without one, all they have to go
on is a name such as `genes`. Keep it to a sentence or two: elrio shows the first 500
characters. Changing a description changes no fingerprint, so the
steps don't have to run again.

`inputs` lists the files the pipeline needs. Your scripts are inputs too. elrio
fingerprints every input, so when you edit `compare_groups.R` it knows which steps
have to run again. If the script were hidden inside a container, any edit would mean
building the container again.

A path is relative to `pipeline.json`, or an `s3://` address. Leave the path out,
as in `"genes": {}`, and whoever starts a run has to give the file. That is right
for a genome, where you don't want to guess. With a path, the person can still give
another file. Keep the files you name inside the pipeline's folder or in S3, because [a
shared server](running.md#what-a-pipeline-may-do-on-a-shared-server) refuses any others.

`tables` lists the samplesheets. `key` is the column that names a sample. `files`
lists the columns that hold file names, so elrio checks those files exist before it
starts. Rows with the same key are one sample with several files, which is how you
list a sample that was sequenced twice.

If those files are FASTQ files, you can add `"from_folder": "fastq"` to the table.
The web pages then offer to fill in the samplesheet from a folder, pairing the
files by name. elrio doesn't offer this by itself, because it can't know which tables
list reads.

## Add a step for each sample

```json
"check_reads": {
  "for_each": "samples",
  "env": { "pixi": "envs/python" },
  "command": { "script": "python {inputs.script} {inputs.reads} {inputs.genes} {params.sample} {outputs.counts}" },
  "inputs": {
    "script": { "from": "inputs.check_reads" },
    "reads": { "from": "row.fastq", "stage_as": "reads/{i}.fastq.gz" },
    "genes": { "from": "inputs.genes" }
  },
  "params": { "sample": "{key}" },
  "outputs": { "counts": { "path": "{key}.counts.tsv" } }
}
```

`for_each` runs the step once per sample, as `check_reads[ctrl_1]`,
`check_reads[ctrl_2]` and so on. `{key}` is the sample's name, and `row.fastq` is
its files from the `fastq` column. `stage_as` says what a file is called inside the
step, and `{i}` counts the files.

A step sees only what is listed under `inputs`. If a script opens a file you forgot
to list, it fails, even on your laptop where the file exists. That is annoying once.
The alternative is a pipeline that works until somebody else runs it.

Files are written to the paths under `outputs`. If the script ends without writing
one of them, the step fails.

## Combine the samples

```json
"compare_groups": {
  "env": { "pixi": "envs/r" },
  "command": { "script": "Rscript {inputs.script} {outputs.de} {inputs.counts}" },
  "inputs": {
    "script": { "from": "inputs.compare_groups" },
    "counts": { "from": "steps.check_reads[*].outputs.counts", "stage_as": "counts/{key}.tsv" }
  },
  "resources": { "cpus": 1, "memory_mb": 2048 },
  "outputs": { "de": { "path": "de.tsv" } }
}
```

There is no `for_each`, so this runs once. `[*]` takes the `counts` file from every
sample. Without it, a step that runs for each sample gets the file of its own
sample.

You never write down the order of the steps. elrio works it out from the inputs, and
runs whatever is ready at the same time.

A script that compares groups also has to know which sample is in which group. Give
it the whole samplesheet, with `tables` and the table's name:

```json
"inputs": {
  "samplesheet": { "from": "tables.samples", "stage_as": "samples.csv" }
}
```

The script reads the file that the run was started with, exactly as somebody wrote it.
Don't list the samplesheet a second time under the pipeline's `inputs`. A new
samplesheet given at the start replaces only the table, so the comparison would go on
using the groups in the old file. That gave a wrong answer in one of our trials, in a
run that said "Succeeded". elrio now refuses to start such a run if both name the same
file. It can't tell if the second one is a copy under another name, or is listed as a
second table.

elrio can't tell which columns your script reads. If it needs `group`, list the values
that column may have under [`accepts`](#handle-samples-that-differ), and elrio refuses a
samplesheet without them before anything runs.

There is a cost when you reuse steps from an earlier run. A step that takes the whole
samplesheet runs again after any change to that file, even in a column it doesn't read.
If the step is slow, do what `examples/expression` does: `check_reads` gets its sample's
group from `"{row.group}"` and writes it into its output.

`resources` says how much to reserve. The default is 1 CPU and 1,024 MB. A container
that goes over its memory is stopped, and elrio says that was the reason.

The command can't read `resources`. If a tool needs a number of threads, make it a
setting under `params` and use `{params.threads}`. fastp, for example, writes
different compressed bytes with 4 threads than with 1, so the thread count is part of
what the step does. Memory isn't, which is why you can raise it and still reuse
finished steps.

## Choose the software

Each step says where its software comes from.

`{ "container": { "image": "quay.io/biocontainers/fastp:1.4.0--…" } }` uses a
container that already exists. Most bioinformatics tools have one at
[BioContainers](https://biocontainers.pro).

`{ "pixi": "envs/r" }` is for your own scripts. The folder lists the packages they
need, and elrio builds the container for you:

```toml
[workspace]
name = "compare-groups"
channels = ["conda-forge", "bioconda"]
platforms = ["linux-64", "linux-aarch64"]

[dependencies]
r-base = "4.4.*"
bioconductor-deseq2 = "*"
```

[pixi](https://pixi.sh) is a package manager for conda packages. Run `pixi lock` in
the folder, and it writes `pixi.lock` with the exact version of every package. elrio
installs from the lock, so you get the same DESeq2 next year. List both platforms:
AWS uses `linux-64`, and a Mac with an Apple chip uses `linux-aarch64`.

We chose pixi over Nix, which pins software even more exactly, because conda has more
of the packages biologists use, and because its errors are easier to act on, for you
and for an AI agent. The containers are large. R with a few packages takes about
1.4 GB.

You can't bring your own Dockerfile yet. If you need one, build the image yourself
and name it under `container`.

## Handle samples that differ

Paired-end and single-end samples need different commands. Add a column to the table
that says which is which, and give the step two versions of its command:

```json
"tables": {
  "samples": {
    "key": "sample", "files": ["fastq_1", "fastq_2"],
    "columns": { "layout": { "if_present": { "column": "fastq_2", "then": "paired", "else": "single" } } }
  }
}
```

```json
"variants": {
  "by": "row.layout",
  "cases": {
    "paired": { "command": { "script": "fastp -i {inputs.r1} -I {inputs.r2} …" } },
    "single": { "command": { "script": "fastp -i {inputs.r1} …" } }
  }
}
```

These choices are made before the run starts, from the samplesheet alone. There are
only a few of them, and there is no way to write your own code in the JSON file.
elrio can therefore show you every step it is going to run before it runs any. If you
need something cleverer, put it in a script.

You can also list the values a column may have:

```json
"accepts": { "status": ["0", "1"] }
```

Without that, a tumour marked `tumour` where the pipeline expects `1` would match no
step. The run would succeed, with no variant calls for that sample.

## Run once per lane, pair or chromosome

[examples/variants](../examples/variants/pipeline.json) does what a tumour and normal
pipeline needs:

| You want a step to run | You write |
|---|---|
| Once per lane of each sample | `"for_each": { "table": "samples", "per": ["sample", "lane"] }` |
| For tumours only | `"for_each": { "table": "samples", "where": { "status": "1" } }` |
| Once per tumour and chromosome | `"for_each": [{ "table": "samples", "where": { "status": "1" } }, "chromosomes"]` |
| With the normal from the same patient | an input with `"match": ["patient"], "where": { "status": "0" }` |

If a tumour's patient has no normal sample, or has two, elrio stops before the run
and names the patient.

The number of steps has to be known before the run. A step that runs once per cluster
found by an earlier step [isn't possible
yet](https://github.com/elrio-io/elrio/issues/79).

## Try it

`elrio plan` checks the whole pipeline without running it. It finds misspelt fields,
missing files, steps that wait for each other in a circle, and inputs that point at
nothing.

To run the folder, first give elrio the pipeline's name:

```console
$ elrio pipelines new count
added pipeline count, code COUNT: its runs are COUNT-1, COUNT-2, …, and its draft runs COUNT-DRAFT-1, …
$ elrio run ./pipelines/count --samplesheet data/samples.csv --header data/words.txt
run COUNT-DRAFT-1  plan …
  count[first]         committed  executed
  count[second]        committed  executed
  report               committed  executed
Succeeded
```

This is `count`, a small pipeline from our tests. A run from a folder is a draft, and
drafts have their own numbers. You will have many while you work, and the numbers you
put in a report should be the runs of a finished version.

When a step fails, `elrio logs <step>` prints what it wrote. Fix the script, then use
`--resume` with the number of the failed run so that you don't wait for the steps
that worked.

## Give it to other people

Adding a version to the catalogue lets anyone start the pipeline by name:

```console
$ elrio pipelines add count ./pipelines/count --version 1.0
added count 1.0 (the default) from the folder …
$ elrio run count --samplesheet data/samples.csv --header data/words.txt
run COUNT-1  plan …
  count[first]         committed  executed
  count[second]        committed  executed
  report               committed  executed
Succeeded
```

elrio copies the folder and its containers into its store at that moment. A version
never changes after that, even if someone edits the folder or the maker of a container
moves its tag. If you want newer software, add version 1.1.

A version can also come from git, with a tag, a branch or a commit:

```sh
elrio pipelines add rnaseq github.com/your-lab/pipelines//rnaseq@rnaseq-v1.1 --version 1.1
elrio pipelines default rnaseq 1.1
```

A symbolic link in a pipeline from git must lead to a file in the same repository, or
elrio refuses the version. Otherwise a link could lead to a private file on the machine
that adds the pipeline, and that file would be copied into the version for others to read.

The first version you add is the default. Later ones aren't until you say so, because
adding a version shouldn't change what a colleague gets when they run `rnaseq`
tomorrow. A version you no longer want can be retired. It can't be deleted, because
old runs refer to it.

## Every field

The [schema](../schema/spec.schema.json) lists every field with a description. Point
your editor or your AI agent at it, and mistakes show up while you type.
