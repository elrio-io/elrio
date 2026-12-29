# Finding mutations in tumours

This example has the shape of a cancer pipeline such as nf-core/sarek, at a size that
runs in a minute or two on a laptop. Each sample was sequenced over several lanes, each
tumour is compared with the normal sample from the same patient, and the work is split
by chromosome. Short Python scripts stand in for the real tools, so that you can read
the whole thing and don't have to download a genome.

| Step | Runs | What it does | Real tool |
|---|---|---|---|
| `align` | Once per sample and lane | Places each read on the genome | bwa-mem |
| `merge_lanes` | Once per sample | Joins the sample's lanes | samtools merge |
| `call` | Once per tumour and chromosome | Finds variants that the patient's normal doesn't have | Mutect2, Strelka |
| `merge_calls` | Once per tumour | Joins the chromosomes | bcftools concat |
| `to_maf` | Once | Makes one table of all variants, with the gene each is in | vcf2maf |

## Run it

From the root of the repository:

```sh
elrio pipelines add variants ./examples/variants --version 1.0
elrio run variants
```

The first command builds a Python container, which takes a minute or two.

It should find three mutations:

| Tumour | Mutation | Gene |
|---|---|---|
| T1 | chr1:500 G>C | GENE_A |
| T1 | chr2:1200 T>A | GENE_B |
| T2 | chr3:300 A>T | GENE_C |

[make_data.py](make_data.py) made the data: a genome of three short chromosomes, and two
patients. Each patient also has an inherited variant, in both the tumour and the normal
sample. A pipeline that compares them properly leaves those out, so if you see five
variants, something is wrong.

## The samplesheets

[data/samples.csv](data/samples.csv) has a row for each lane, with `patient`, `status`
(`0` for normal, `1` for tumour), `sample`, `lane` and `fastq`. The pipeline refuses any
other `status`, because a tumour with a misspelt status would otherwise be skipped
without an error.

[data/chromosomes.csv](data/chromosomes.csv) lists the chromosomes to look at.

[Write a pipeline](../../docs/writing-pipelines.md#run-once-per-lane-pair-or-chromosome)
explains how `pipeline.json` says all this.
