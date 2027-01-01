# Let people choose settings

In this guide you add two settings to a pipeline: a switch that turns a step off, and a
number. Whoever starts a run then chooses them in a form, and nobody edits
`pipeline.json`. It takes about 10 minutes. You need the `reads` pipeline from [Turn your
scripts into a pipeline](write-a-pipeline.md), which is also in
[examples/reads](../examples/reads/pipeline.json).

## 1. List the settings

Add this to `pipeline.json`, above `steps`:

```json
"settings": {
  "filter": {
    "type": "yes_no",
    "default": true,
    "description": "Leave short reads out before counting."
  },
  "min_length": {
    "type": "number",
    "min": 1,
    "default": 50,
    "description": "The shortest read to keep, in bases."
  }
}
```

| `type` | What a person chooses | Extra fields |
|---|---|---|
| `choice` | One of the values that you list | `choices`, such as `["narrow", "broad"]` |
| `number` | A whole number | `min` and `max`, if you want limits |
| `text` | Any text on one line, such as `HLA-A*02:01` or `Control (24 h)` | |
| `yes_no` | Yes or no | |
| `options` | Options for a program, such as `--gzip --name 'a b'` | |

A `text` can't start with `-`, because a program could take it as an option. elrio also
refuses two texts that make such a word together, as in `{settings.a}-{settings.b}` when `a` is
empty. Negative numbers, such as `-0.5`, are fine.

A decimal number, such as `0.05`, is `text`. Without a `default`, every run has to choose a
value.

## 2. Use them in a step

Add this step. It runs only if `filter` is yes, and `{settings.min_length}` becomes the number:

```json
"filter": {
  "for_each": "samples",
  "when": { "setting": "filter", "equals": true },
  "env": { "container": { "image": "python:3.13-slim" } },
  "command": {
    "script": "zcat {inputs.reads} | paste - - - - | awk -F '\\t' 'length($2) >= {settings.min_length}' | tr '\\t' '\\n' | gzip -n > {outputs.reads}"
  },
  "inputs": { "reads": { "from": "row.fastq", "stage_as": "reads/{i}.fastq.gz" } },
  "outputs": { "reads": { "path": "{key}.fastq.gz" } }
}
```

## 3. Say what happens without that step

`count` now reads the filtered file. In its `inputs`, change `reads` to:

```json
"reads": {
  "from": "steps.filter.outputs.reads",
  "otherwise": "row.fastq",
  "stage_as": "reads/{i}.fastq.gz"
}
```

`otherwise` is what it reads when `filter` is left out. Without that line, `count` would be
left out too, because it needs a file that nobody makes.

## 4. Try both

```sh
elrio plan . --filter no
```

```
e65311ff64e56046a46fb6ad72dadc39a90da2de9dee0c8c39a6306eeebc0e96
  filter: no (default yes)
  min_length: 50
  filter               left out: filter is no
```

The long code stands for this pipeline, these files and these settings. Under it are the
settings, and the steps that would not run. `elrio run . --help` lists the settings too:

```
      --filter <yes|no>            Leave short reads out before counting. (default yes)
      --min-length <NUMBER>        The shortest read to keep, in bases. (default 50)
```

A value that the setting can't have stops the run before anything starts:

```
error: 1 problem, so nothing was run:
  - min_length must be a whole number, 1 or more, not "0"
```

When you [add the pipeline](share-a-pipeline.md), its form in the web UI gets a **Settings**
part. The page of each run lists every setting, with the ones that somebody changed in bold.

## More that settings can do

**Choose between two commands.** Give a step `variants` that go by a setting:

```json
"variants": {
  "by": "settings.peaks",
  "cases": {
    "narrow": { "command": { "script": "macs3 callpeak -t {inputs.bam} …" } },
    "broad": { "command": { "script": "macs3 callpeak --broad -t {inputs.bam} …" } }
  }
}
```

**Ask for more than one thing.** A list under `when` runs the step only if all of it holds:

```json
"when": [
  { "setting": "trim", "equals": true },
  { "setting": "peaks", "equals": "broad" }
]
```

**Let people add options to a program.** A setting of type `options` takes what a person would
type after the program's name:

```json
"settings": { "star_extra": { "type": "options", "default": "" } }
```

In the step, write `STAR --runThreadN 8 {settings.star_extra}`. Each word becomes an argument of
its own, and quotes keep words together. Don't offer this for a program that has an option to run
a command, as `tar` does, because whoever starts the run could then run any command in that step.

**Let a run go without a file.** Mark the file as `optional` under `inputs`:

```json
"blacklist": { "optional": true, "description": "Regions to ignore, as BED." }
```

A step that reads it is left out when nobody gives the file. To run the step anyway, write
`"optional": true` on the step's input as well. `{inputs.blacklist}` is then empty in its
command.

## What to know

- **A program gets each value as one argument,** whatever is in it, so a command needs no quotes
  around `{settings.label}`. [Values in a command](pipeline-json.md#values-in-a-command) has the
  details.
- **With variants, a step is left out if any sample uses a variant that lacks its file.** It
  is then left out for all samples. A variant that no sample uses doesn't matter.
- **Another value gives the steps that use it other work to do.** With
  [`--reuse-from`](run-from-terminal.md#reuse-earlier-work), elrio keeps the steps that the
  value doesn't touch, and says first which settings differ.
- **Don't make a setting for memory or processors, or for a password.** Settings are saved in
  the run's history, where everyone who sees the run can read them.
- **elrio refuses a run that would have no steps left.**

[Every field in pipeline.json](pipeline-json.md#settings) lists all of this to look up.
