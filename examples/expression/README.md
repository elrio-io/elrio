# Comparing gene expression between two groups

This is the kind of analysis a data scientist often has as a few scripts: count reads,
compare the groups with DESeq2, and write a report. Here it is as a pipeline that a
colleague can start.

| Step | Runs | What it does |
|---|---|---|
| `check_reads` | Once per sample | [Counts](scripts/check_reads.py) the reads for each gene, and checks their number, quality and GC content |
| `compare_groups` | Once | [Compares](scripts/compare_groups.R) the treated samples with the controls using DESeq2, and draws a volcano plot |
| `report` | Once | [Writes](scripts/report.py) an HTML report with the checks, the genes that changed and the plot |

## Run it

From the root of the repository:

```sh
elrio pipelines add expression ./examples/expression --version 1.0
elrio run expression
```

The first command builds two containers, one with Python and one with R, DESeq2 and
ggplot2. That takes a few minutes the first time. The run takes about ten seconds.

It should find two genes that changed: GENE003, with a log2 fold change of about 2.05,
and GENE007, with about -1.76. [make_data.py](make_data.py) made the data, with six
samples, 100 genes and about 20,000 reads for each sample. In the treated samples it made
GENE003 four times higher and GENE007 four times lower, and changed nothing else.

## Use your own samples

Make a samplesheet with the columns `sample`, `group` and `fastq`, like
[data/samples.csv](data/samples.csv). `group` is `control` or `treated`. Your genes go in
a FASTA file like [data/genes.fa](data/genes.fa):

```sh
elrio run expression --samplesheet my-samples.csv --genes my-genes.fa
```

The counting script is a simple one, made for this example's short genes. For real data,
use a proper aligner or salmon in its place.

[Turn your scripts into a pipeline](../../docs/write-a-pipeline.md) explains how to write a
`pipeline.json`, with a smaller example.
