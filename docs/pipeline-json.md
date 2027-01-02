# Every field in pipeline.json

This page lists what you can write in `pipeline.json`. To learn how to write one, start with
[Turn your scripts into a pipeline](write-a-pipeline.md).

If your editor supports JSON Schema, point it at
[spec.schema.json](../schema/spec.schema.json). It then marks mistakes as you type.

Names of inputs, tables, settings, steps, outputs and parameters can have letters, digits and `_`, and
can't start with a digit. Use each name once in its list: elrio refuses a file with two steps
called `trim`, and says which line the second one is on. A step and an input can share a name.

## The whole file

| Field | Required | What it is |
|---|---|---|
| `scheme` | Yes | The version of this format. Always `1` |
| `pipeline` | | The pipeline's name, such as `rnaseq` |
| `description` | | What the pipeline does, for the people who start it. elrio shows the first 500 characters |
| `inputs` | | The files the pipeline needs. See [Inputs](#inputs) |
| `tables` | | Its samplesheets. See [Tables](#tables) |
| `settings` | | What a person may choose for each run. See [Settings](#settings) |
| `steps` | Yes | What to run. See [Steps](#steps) |

## Inputs

```json
"inputs": {
  "genome": { "description": "The genome, as FASTA." },
  "count_script": { "path": "scripts/count.py" }
}
```

| Field | What it is |
|---|---|
| `path` | Where the file is, starting from the folder of `pipeline.json`, or an `s3://` address. Without it, the file has to be given for every run |
| `description` | What the file is, for the people who choose it |
| `optional` | `true` if a run may go without the file. Steps that read it are then left out, unless their own input is `optional` too or has an `otherwise` |

## Tables

```json
"tables": {
  "samples": {
    "path": "data/samples.csv",
    "key": "sample",
    "files": ["fastq_1", "fastq_2"],
    "accepts": { "status": ["0", "1"] }
  }
}
```

| Field | Required | What it is |
|---|---|---|
| `key` | Yes | The column with the sample's name. Rows with the same name are one sample |
| `path` | | Where the CSV file is. Without it, it has to be given for every run |
| `description` | | What the table lists, for the people who fill it in |
| `files` | | The columns that name files. A path starts from the table's own folder |
| `accepts` | | The only values a column may have |
| `prefill` | | The value that the form in the web UI fills in for a column in every row when it builds the table from a folder, such as `"prefill": { "strandedness": "auto" }`. The table needs `from_folder`, and `accepts` must list the value |
| `from_folder` | | `"fastq"` lets the form in the web UI fill in the table from a folder of FASTQ files |
| `columns` | | Extra columns that elrio works out. See below |

Rows of one sample can have different files. In a column that isn't under `files`, they must
have the same value, unless a step uses `per` to run for each value.

### Columns that elrio works out

| Write | You get |
|---|---|
| `{ "if_present": { "column": "fastq_2", "then": "paired", "else": "single" } }` | One value if the column is filled in, and the other if it is empty |
| `{ "lookup": { "columns": ["strand"], "map": { "+": "forward", "-": "reverse" } } }` | The value that `map` gives for the column. For several columns, join their values with `\|` |
| `{ "count": { "column": "fastq" } }` | How many files the sample has in that column |

## Settings

```json
"settings": {
  "trim": { "type": "yes_no", "default": true, "description": "Cut adapters off the reads." },
  "peaks": { "type": "choice", "choices": ["narrow", "broad"], "default": "narrow" },
  "min_length": { "type": "number", "min": 1, "max": 500, "default": 20 },
  "label": { "type": "text" }
}
```

| Field | Required | What it is |
|---|---|---|
| `type` | Yes | `"choice"`, `"number"` for a whole number, `"text"`, `"yes_no"`, or `"options"` for options of a program |
| `description` | | What it does, for the people who choose it |
| `default` | | The value if nobody chooses one. For `yes_no` it is `true` or `false`. Without it, every run has to choose |
| `choices` | For `choice` | The values to choose from |
| `min`, `max` | | The smallest and largest `number` |

A `text` is one line, and can't start with `-` unless a digit or `.` follows. The words of
`options` can, and each is [an argument of its own](#values-in-a-command). Each setting is also an
option of `elrio run`, so it can't have the name of an input or of one of elrio's own options. If
the pipeline has several tables, it can't have the name of a table either. [Let people choose settings](settings.md) shows how to use them.

## Steps

```json
"steps": {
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
}
```

| Field | Required | What it is |
|---|---|---|
| `env` | Yes | [The software](#env) |
| `command` | Yes | [What to run](#command). A step with `variants` can have it there |
| `outputs` | Yes | [The files the step makes](#outputs-of-a-step) |
| `inputs` | | [The files the step reads](#inputs-of-a-step) |
| `for_each` | | [What to run it once for](#for_each). Without it, the step runs once |
| `params` | | Settings for the command, such as `{ "threads": 4 }`: text, whole numbers, `true` and `false`, or a list of texts. Write a decimal number as text, `"0.05"` |
| `resources` | | `cpus`, 1 unless you say otherwise, and `memory_mb`, 1024 unless you say otherwise |
| `variants` | | [A different command for some samples](#variants) |
| `kind` | | `"decision"` for a step that [decides whether others run](#kind-and-when) |
| `when` | | [Runs this step only with a certain setting, or after a certain decision](#kind-and-when) |

### env

| Write | The step runs in |
|---|---|
| `{ "container": { "image": "python:3.13-slim" } }` | That container |
| `{ "pixi": "envs/r" }` | A container that elrio builds from the package list in that folder |
| `{ "process": {} }` | No container. It is meant for elrio's own tests. The step can then read anything on the computer, and a server with logins refuses it |

### command

| Write | What happens |
|---|---|
| `{ "script": "sort {inputs.a} > {outputs.b}" }` | `sh` runs the command. The step fails as soon as one command in it does, even in the middle of a pipe |
| `{ "argv": ["sort", "-o", "{outputs.b}", "{inputs.a}"] }` | The program runs directly, without a shell |

elrio fills in these names. For a real brace, write it twice: `{{` or `}}`.

| Name | Becomes | Can be used in |
|---|---|---|
| `{inputs.reads}` | The path of that input, or the paths of all its files, each an argument of its own | `command` |
| `{outputs.count}` | The path of that output | `command` |
| `{params.threads}` | That setting | `command` |
| `{settings.peaks}` | What was chosen for that setting. Yes and no become `true` and `false` | `command`, `params`, `path`, `stage_as` |
| `{key}` | The sample's name | `command`, `params`, `path`, `stage_as` |
| `{row.group}` | The value in that column of the sample's row | `command`, `params`, `path`, `stage_as` |
| `{i}` | The number of the file in a list | `stage_as` |

#### Values in a command

A program gets each value as one argument, whatever is in it. With
`plot --label {row.label} --min 20`, the labels `day 3`, `c.76A>T` and `5'UTR` all reach `plot` as
they are in the samplesheet, and the command needs no quotes.

- **For several arguments, use a list.** With `"params": { "chroms": ["chr1", "chr2"] }`,
  `{params.chroms}` is two arguments. The text `"chr1 chr2"` would be one.
- **Write a program's options in the command itself,** as in `trim_galore --gzip {inputs.reads}`, or
  as a list. An empty text is still an argument, and an empty list is none.
- **A value can't start with `-` and a letter** if it comes from a samplesheet or a setting,
  because the program could take it as an option. `--label={row.label}` is fine with any value.
- **In some places, only some values work:** numbers, yes and no, a choice, `{key}`, a column with
  `accepts`, and what `pipeline.json` says itself. These places are single quotes, `[[ … ]]`,
  `((…))`, `${{…}}` and the lines after `<<'END'`. Other text could be read as code there, so elrio
  refuses the pipeline when you add it, and says what to change. After `<<'END'` and in `((…))`
  and `${{…}}`, a choice with a space doesn't work either. To compare text, write
  `[ {row.label} = control ]`. To use it in awk, put it in a variable:
  `LABEL={row.label} awk '{{ print ENVIRON["LABEL"], $1 }}'`.
- **elrio can't protect code that you write for another program** in double quotes or after `<<END`,
  as in `python -c "…"`, `python - <<END` or `eval "…"`. That program reads the value as code. Give it
  as an argument there too: `python script.py {row.label}`.
- **In a script, text from outside the pipeline can't have `$(`, `${` or a backtick,** because bash
  runs these where a script counts with a value. elrio says so before the run starts.
  In a command written as a list, they are fine.

### Inputs of a step

| Field | What it is |
|---|---|
| `from` | Where the file comes from. Required. See the next table |
| `stage_as` | The name the file gets inside the step. For several files it must contain `{key}` or `{i}` |
| `match` | Take the files whose rows have the same value in these columns, such as `["patient"]` |
| `where` | Take only files whose rows have these values, such as `{ "status": "0" }` |
| `optional` | `true` leaves the input out when the column of the table is empty. Otherwise an empty column is an error. It also keeps the step when the file is an optional input that nobody gave, or comes from a step that was left out. Its name in the command is then empty |
| `otherwise` | What to read, written as in `from`, when the file in `from` isn't there because a setting left its step out, or because nobody gave it |

| `from` | Which file |
|---|---|
| `inputs.genome` | One of the pipeline's inputs |
| `row.fastq` | The files in that column for this sample |
| `tables.samples` | The whole samplesheet, as it was given |
| `steps.count.outputs.count` | What `count` made for the same sample |
| `steps.count[*].outputs.count` | What `count` made for every sample, in alphabetical order of sample name |
| `steps.count[liver_1].outputs.count` | What `count` made for one sample, whichever sample this step is for |
| `steps.index.outputs.folder/genome.fa` | One file in a folder that a step made |

### Outputs of a step

| Field | What it is |
|---|---|
| `path` | The file's name. Required |
| `kind` | `"file"`, unless you write `"dir"` for a folder |
| `result` | `true` if the file is a result of the pipeline even though a later step reads it. [Cleaning up a run](free-space.md) keeps it |
| `determinism` | How the file should be compared between runs. Leave it out |
| `table` | Says that the file is a table that later steps run once per row of. See below |

A `table` is a CSV file that the step writes, with these fields. [For each thing that an
earlier step finds](repeat-a-step.md#for-each-thing-that-an-earlier-step-finds) has an example.

| Field | What it is |
|---|---|
| `key` | The column that names each row. Required. A name that appears twice fails the step. Names can have letters, digits, `_`, `.` and `-` |
| `files` | The columns that name files. The same step must make those files, and the table names them relative to its own folder |
| `values` | The other columns that later steps read |
| `max_rows` | The most rows it may have. With more, the step fails. Without it, there is no limit |

### for_each

| Write | The step runs once for |
|---|---|
| `"samples"` | Each sample in the table |
| `{ "table": "samples", "per": ["sample", "lane"] }` | Each different pair of values in these columns |
| `{ "table": "samples", "where": { "status": "1" } }` | Each sample with this value |
| `["samples", "chromosomes"]` | Each pair of a sample and a chromosome |
| `"steps.cluster.outputs.clusters"` | Each row of a [table](#outputs-of-a-step) that the step `cluster` makes during the run. It can stand wherever a table's name can |

[Run a step for each sample, lane or pair](repeat-a-step.md) has examples.

### kind and when

A step can depend on a [setting](#settings). It is left out if the setting has another value:

```json
"when": { "setting": "trim", "equals": true }
```

The steps that need its files are then left out too, unless they have an `otherwise` or an
`optional` input. For several conditions, write a list. All of them must hold.

A step can also decide whether later steps run. This one writes its decision to a file:

```json
"enough_reads": {
  "kind": "decision",
  "env": { "container": { "image": "python:3.13-slim" } },
  "command": { "script": "python {inputs.script} {inputs.counts} {outputs.decision}" },
  …
  "outputs": { "decision": { "path": "decision.json" } }
}
```

The file must contain `{ "value": "yes" }`, with any text as the value. Another step then
runs only if the value is the one it names:

```json
"when": { "decision": "enough_reads", "equals": "yes" }
```

Otherwise that step, and the steps that need its files, are skipped.

### variants

| Field | What it is |
|---|---|
| `by` | The column that decides, such as `row.layout`, or a setting, such as `settings.peaks` |
| `cases` | For each value, what is different: `command`, `inputs`, `outputs` or `params`. The command replaces the step's own. The others are added to the step's |
