# Choose the software for a step

Every step runs in a container: a package that holds a program and everything it needs.
You choose it with `env`, in one of two ways.

| Your step uses | Use |
|---|---|
| One tool that others have packaged, such as salmon or samtools | [A ready-made container](#use-a-ready-made-container) |
| Your own script, with R or Python packages | [A list of packages](#list-the-packages-you-need) |

## Use a ready-made container

```json
"env": { "container": { "image": "quay.io/biocontainers/fastp:1.4.0--…" } }
```

Most bioinformatics tools have a container at [BioContainers](https://biocontainers.pro).
Search for the tool there, and copy the full name of the version you want.

elrio looks up exactly what the name stands for before each run and records it. When you
[save a version](share-a-pipeline.md) of your pipeline, that is fixed for good, even if the
maker changes the container later.

## List the packages you need

elrio can build the container from a list of conda packages. It uses a tool called
[pixi](https://pixi.sh), which you need to [install](https://pixi.sh) on your computer.

1. Make a folder in your pipeline, such as `envs/r`, with a file called `pixi.toml`:

   ```toml
   [workspace]
   name = "compare-groups"
   channels = ["conda-forge", "bioconda"]
   platforms = ["linux-64", "linux-aarch64"]

   [dependencies]
   r-base = "4.4.*"
   bioconductor-deseq2 = "*"
   ```

   Keep both platforms. AWS uses the first, and a Mac with an Apple chip uses the second.

2. In that folder, run `pixi lock`. It writes `pixi.lock`, with the exact version of every
   package, so that you get the same DESeq2 next year. Keep both files with your pipeline.

3. Name the folder in the step:

   ```json
   "env": { "pixi": "envs/r" }
   ```

elrio builds the container the first time it needs it. This takes a few minutes, and R with
a few packages takes about 1.4 GB. After that it is ready at once, until you change the
list.

If you change `pixi.toml`, run `pixi lock` again. If the two files don't match, the build
fails.

## Give a step more memory or CPUs

A step gets 1 CPU and 1,024 MB of memory unless you ask for more:

```json
"resources": { "cpus": 4, "memory_mb": 16000 }
```

On AWS, elrio starts [a machine that is large
enough](look-after-aws.md#choose-the-largest-worker-machine) for it.

A step that uses more memory than that is stopped. To see how much a step really used, open
it on the run's page.

The command can't read these numbers. If a tool needs a number of threads, set it as a
parameter:

```json
"params": { "threads": 4 },
"command": { "script": "salmon quant --threads {params.threads} …" }
```

You give the number twice because the two differ in what they affect. Some tools write
slightly different results with a different number of threads, so elrio runs the step again
when `threads` changes. It doesn't when only `resources` does.

## What isn't possible yet

You can't give elrio [a Dockerfile of your
own](https://github.com/elrio-io/elrio/issues/152). Build the image yourself, put it where
elrio can download it, and name it under `container`.
