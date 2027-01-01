# Turn your scripts into a pipeline

In this guide you take two Python scripts that work and turn them into a pipeline. It
takes about 15 minutes. You need elrio and the `elrio` folder from
[Run your first pipeline](first-pipeline.md).

The scripts count sequencing reads. `count.py` counts the reads in one file, and
`combine.py` puts the counts in one table. Without elrio, you would run them like this:

```sh
for s in liver_1 liver_2 kidney_1; do
  python scripts/count.py data/$s.fastq.gz $s.txt
done
python scripts/combine.py reads.tsv liver_1.txt liver_2.txt kidney_1.txt
```

You can use your own scripts in their place. They need no changes for elrio if:

- they take the names of all their files from the command line, and
- they write no other files, such as a log, in the current folder. A script that needs one
  can [write it to `tmp/`](#where-a-step-can-read-and-write).

## 1. Make a folder

Open a terminal and go to the `elrio` folder that you cloned. Then copy the scripts and the
data from the example into a new folder:

```sh
mkdir my-pipeline
cp -r examples/reads/scripts examples/reads/data my-pipeline/
cd my-pipeline
```

The data has a samplesheet, `data/samples.csv`, with one row for each sample:

```
sample,fastq
liver_1,liver_1.fastq.gz
liver_2,liver_2.fastq.gz
kidney_1,kidney_1.fastq.gz
```

The file names in it start from the samplesheet's own folder.

## 2. List your files

Create `pipeline.json` in the new folder. It starts with the files the pipeline needs:

```json
{
  "scheme": 1,
  "pipeline": "reads",
  "inputs": {
    "count_script": { "path": "scripts/count.py" },
    "combine_script": { "path": "scripts/combine.py" }
  },
  "tables": {
    "samples": { "path": "data/samples.csv", "key": "sample", "files": ["fastq"] }
  },
  "steps": {
  }
}
```

- `scheme` is the version of this file format. It is always 1.
- `pipeline` is the pipeline's name.
- `inputs` lists files and gives each a name to use later. Scripts go here too, so that
  elrio notices when you edit one.
- `tables` lists samplesheets. `key` is the column with the sample's name, and `files`
  names the columns that hold files.

## 3. Add a step that runs for each sample

Put this between the braces of `steps`:

```json
"count": {
  "for_each": "samples",
  "env": { "container": { "image": "python:3.13-slim" } },
  "command": { "script": "python {inputs.script} {inputs.reads} {outputs.count}" },
  "inputs": {
    "script": { "from": "inputs.count_script" },
    "reads": { "from": "row.fastq", "stage_as": "reads/{i}.fastq.gz" }
  },
  "outputs": { "count": { "path": "{key}.txt" } }
}
```

Compare the `command` with the first command above. It is the same, with names in braces
where the files were. elrio fills them in.

- `for_each` runs the step once for each sample. It takes the place of the `for` loop.
- `env` is the software. A container is a small Linux system with programs already in it.
  This step uses a public one that has Python.
- `inputs` lists every file the step reads. `row.fastq` is the file in the `fastq` column
  of this sample's row. `stage_as` is the name the file gets inside the step, under
  `in/`. `{i}` is a number, in case a sample has several files.
- `outputs` lists the files the step makes. `{key}` is the sample's name.

A step gets one processor and 1 GB of memory. For an aligner, or anything else that needs
more, add a line such as `"resources": { "cpus": 8, "memory_mb": 32000 }` to the step.

## 4. Add a step that combines them

After the closing brace of `count`, add a comma, and then:

```json
"combine": {
  "env": { "container": { "image": "python:3.13-slim" } },
  "command": { "script": "python {inputs.script} {outputs.table} {inputs.counts}" },
  "inputs": {
    "script": { "from": "inputs.combine_script" },
    "counts": { "from": "steps.count[*].outputs.count", "stage_as": "counts/{key}.txt" }
  },
  "outputs": { "table": { "path": "reads.tsv" } }
}
```

There is no `for_each`, so this step runs once. `steps.count[*].outputs.count` means the
`count` file of every sample. Because `combine` needs those files, elrio knows that it has
to run after `count`. You never write the order of the steps down.

**The files arrive in alphabetical order of sample name, not in the samplesheet's order.**
Here `kidney_1` comes first, although it is the last row, and `s10` would come before `s2`.
If your script treats the first files as the controls, for example, give it [the whole
samplesheet](#common-problems-with-scripts) too, and have it look up each sample's group
there.

The finished file is
[examples/reads/pipeline.json](../examples/reads/pipeline.json), if you want to compare.

## 5. Check it

```sh
elrio plan .
```

If something is wrong, elrio names it. For example, with a mistyped output:

```
error: step count[kidney_1]: `{outputs.counts}` is not declared by this step
```

If all is well, it prints a long code, which stands for exactly this pipeline and these
files. You don't need to write it down.

## 6. Run it

Tell elrio the pipeline's name once, then run the folder. The name is the one in
`pipeline.json`:

```sh
elrio pipelines new reads
elrio run .
```

```
run READS-DRAFT-1  plan ce06fdb2…
  combine              committed  executed
  count[kidney_1]      committed  executed
  count[liver_1]       committed  executed
  count[liver_2]       committed  executed
Succeeded
```

`pipelines new` only sets up the name, so that you can run the folder while you work on it.
When it is ready, `elrio pipelines add` saves a version that others can run, as in [Run your
first pipeline](first-pipeline.md).

The first run takes a little longer, because Docker downloads the container. To see the
table, start `elrio serve`, open http://127.0.0.1:8080, and click the run and then
`reads.tsv`:

| sample | reads |
|---|---|
| kidney_1 | 143 |
| liver_1 | 120 |
| liver_2 | 95 |

The counts are the same as from the scripts by hand. Only the order of the rows differs,
because `combine.py` writes them in the order it gets the files. Before you go on, check your
own pipeline against your scripts in the same way.

## Where a step can read and write

Every step gets a folder of its own, with three folders in it:

| Folder | What it is for |
|---|---|
| `in/` | The step's inputs. A step can't see any other file, even on your own computer |
| `out/` | The step's outputs. `{outputs.table}` stands for `out/reads.tsv` |
| `tmp/` | Temporary files. They are deleted afterwards |

A step starts in the folder that holds these three. Writing anywhere else, including directly
in that folder, fails with `Read-only file system`. To keep a script's log, list it as an
output. If you don't need the file, write it to `tmp/`.

A step can't reach the internet
either, so a file that your script used to download has to be an input. That way the
pipeline still works when the website is down.

## Common problems with scripts

- **Braces in a command.** elrio reads `{…}` as a name to fill in. To write real braces,
  double them: `awk '{{print $1}}'`.
- **`bash` features.** Commands run with `sh`. For something only bash has, such as
  `<(…)`, write `bash -c '…'`.
- **A script that imports another of yours.** List both files as inputs, and use `stage_as`
  to put them in the same folder with their real names, such as `"code/main.py"` and
  `"code/helper.py"`. If the first input is called `main`, run it with `python {inputs.main}`,
  which stands for `in/code/main.py`.
- **A comparison that needs the groups.** Give the step the whole samplesheet, as
  `{ "from": "tables.samples", "stage_as": "samples.csv" }`. It is then at
  `in/samples.csv`. Don't list the same file under `inputs` as well: elrio would refuse to
  start a run with a new samplesheet, because the step would still get the old groups.
- **`grep` or `head`.** Some everyday commands [count as
  failures](failed-runs.md#2-fix-it).

## Next

- [Run a step for each sample, lane or pair](repeat-a-step.md), for tumor and normal
  pairs, or work split by chromosome
- [Let people choose settings](settings.md), such as a number or a step to skip, when they
  start a run
- [Choose the software for a step](software.md), when no ready-made container fits
- [Share a pipeline with your team](share-a-pipeline.md)
- [Every field in pipeline.json](pipeline-json.md), to look things up
