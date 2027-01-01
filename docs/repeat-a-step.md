# Run a step for each sample, lane or pair

This page shows how to make a step run once for each sample, lane, chromosome, or tumor and
normal pair, and how to treat some samples differently. It assumes that you have [written a
pipeline](write-a-pipeline.md).

Each snippet goes into a step in `pipeline.json`. Most come from
[examples/variants](../examples/variants/README.md), a small cancer pipeline that you can
run. Its samplesheet, `samples`, starts like this. A `status` of 1 is a tumor, and 0 is a
normal sample:

```
patient,status,sample,lane,fastq
P1,0,N1,L001,N1_L001.fastq.gz
P1,1,T1,L001,T1_L001.fastq.gz
P1,1,T1,L002,T1_L002.fastq.gz
```

## Once for each sample

```json
"for_each": "samples"
```

Rows with the same sample name count as one sample. This step gets all of that sample's
files.

## Once for each lane

```json
"for_each": { "table": "samples", "per": ["sample", "lane"] }
```

This runs three times for the rows above. In the step, `{row.sample}` and `{row.lane}` are
the names of the two.

To join the lanes afterwards, add a step that runs for each sample and takes all of its
lanes. `match` picks the lanes with the same sample name:

```json
"for_each": "samples",
"inputs": {
  "lanes": { "from": "steps.align[*].outputs.aligned", "match": ["sample"], "stage_as": "lanes/{i}.tsv" }
}
```

## Only for some samples

```json
"for_each": { "table": "samples", "where": { "status": "1" } }
```

This runs for tumors only.

## For each tumor, with the normal of the same patient

```json
"for_each": { "table": "samples", "where": { "status": "1" } },
"inputs": {
  "tumor":  { "from": "steps.merge_lanes.outputs.aligned" },
  "normal": { "from": "steps.merge_lanes.outputs.aligned", "match": ["patient"], "where": { "status": "0" } }
}
```

`tumor` is the file of the step's own sample. `normal` is the one with the same patient and
a status of 0. If a patient has no normal sample, or two, elrio stops before the run and
names the patient.

## For each chromosome

List the chromosomes in a second table, and give both tables:

```json
"for_each": [{ "table": "samples", "where": { "status": "1" } }, "chromosomes"]
```

This runs once for each pair of a tumor and a chromosome.

## A different command for some samples

Paired-end and single-end samples need different commands. First, add a column to the
table that says which is which. elrio works it out from whether the second file is there:

```json
"samples": {
  "key": "sample", "files": ["fastq_1", "fastq_2"],
  "columns": { "layout": { "if_present": { "column": "fastq_2", "then": "paired", "else": "single" } } }
}
```

Then give the step a command for each:

```json
"variants": {
  "by": "row.layout",
  "cases": {
    "paired": {
      "command": { "script": "fastp -i {inputs.r1} -I {inputs.r2} …" },
      "inputs": { "r2": { "from": "row.fastq_2", "optional": true } }
    },
    "single": { "command": { "script": "fastp -i {inputs.r1} …" } }
  }
}
```

`optional` lets a sample leave `fastq_2` empty. Without it, elrio refuses the samplesheet,
because an empty file name is usually a mistake.

## Refuse a misspelled value

```json
"accepts": { "status": ["0", "1"] }
```

Add this to the table. Without it, a tumor marked `tumor` in place of `1` would match no
step. The run would succeed, with no results for that sample.

## For each thing that an earlier step finds

Sometimes only the run itself can say how many times a step should run, such as once for
each cell cluster that an earlier step finds. That step then writes a table, a CSV file
with one row for each cluster:

```
cluster,cells,size
c1,cells/c1.txt,2140
c2,cells/c2.txt,310
```

Declare the table on the output, and name that output in the later step's `for_each`:

```json
"cluster": {
  "command": { "script": "Rscript {inputs.script} {outputs.clusters} {outputs.cells}" },
  …
  "outputs": {
    "clusters": {
      "path": "clusters.csv",
      "table": { "key": "cluster", "files": ["cells"], "values": ["size"], "max_rows": 50 }
    },
    "cells": { "path": "cells", "kind": "dir" }
  }
},
"markers": {
  "for_each": "steps.cluster.outputs.clusters",
  "inputs": { "cells": { "from": "row.cells" } },
  …
}
```

`files` lists the columns that name files. The step that writes the table must also make
those files, in one of its outputs, and the table names them relative to its own folder.
`values` lists the other columns that later steps read, here as `{row.size}`.

Before the run, elrio says "up to 50 times" for `markers`, because of `max_rows`. When
`cluster` finishes, elrio checks its table, and then starts `markers` once for each row. If the
table has more than 50 rows, lacks a column, has the same cluster twice or names a file that
isn't there, `cluster` fails and the run says why. Without `max_rows` there is no limit, and
the preview says "once per row".

If you reuse `cluster` from an earlier run, its table is reused with it.

## Only for the samples that pass a check

A check that reads every sample's results can write a table of the samples that passed:

```json
"check": {
  "inputs": { "logs": { "from": "steps.align[*].outputs.log", "stage_as": "logs/{key}.txt" } },
  …
  "outputs": { "passed": { "path": "passed.csv", "table": { "key": "sample" } } }
},
"count": {
  "for_each": "steps.check.outputs.passed",
  "inputs": { "aligned": { "from": "steps.align.outputs.aligned" } },
  …
}
```

The key is `sample`, as in the samplesheet, so `count` gets what `align` made for that same
sample. The samples that aren't in the table have no `count`. If none passed, `count` doesn't
run, and the run still succeeds. A later step that gathers every count would then have nothing
to read, so in that case `check` fails and the run says so.

## What isn't possible yet

- A step that makes a table can't have a `for_each` itself. One step has to write the table
  for the whole run.
- A step can't run again and again until a check passes. That is [an idea for
  later](https://github.com/elrio-io/elrio/issues/237).
