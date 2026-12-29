# Does elrio give the same gene counts as nf-core?

nf-core runs its RNA-seq pipeline on 8 human samples for every release, and
publishes the results. On 21 October 2026 we ran the salmon part of that pipeline in
elrio, with the same samples, reference, containers and arguments as nf-core/rnaseq
3.26.0, and compared the gene counts.

| Sample | Genes with the same count | Within one read |
|---|---|---|
| K562_REP1 | 95.2% | 99.92% |
| K562_REP2 | 93.4% | 99.89% |
| GM12878_REP1 | 94.9% | 99.94% |
| GM12878_REP2 | 95.4% | 99.94% |
| H1_REP1 | 85.5% | 99.87% |
| H1_REP2 | 86.1% | 99.88% |
| MCF7_REP1 | 86.6% | 99.86% |
| MCF7_REP2 | 86.0% | 99.89% |

That is out of 57,333 genes. The total number of reads per sample is the same to
within 0.00001%, so the differences are reads that moved between genes with similar
sequences.

We think this comes from salmon, which divides its work between threads and doesn't
give exactly the same counts twice. When we ran our own pipeline twice, on two of
these samples, 4,066 of 114,672 counts differed and 17 of them by more than one read
and 1%. We haven't run nf-core's pipeline twice to see whether it differs from itself
by as much.

## What we ran

| nf-core step | Step here | What is the same |
|---|---|---|
| CUSTOM_GTFFILTER | `gtf_filter` | Its logic, adapted in `gtf_filter.py` under nf-core's MIT licence, and its container |
| MAKE_TRANSCRIPTS_FASTA | `transcripts` | `rsem-prepare-reference` and its container |
| SALMON_INDEX | `salmon_index` | salmon 1.10.3, with the genome as decoys |
| TRIMGALORE | `trimgalore` | Trim Galore 2.1.0 with the same options |
| SALMON_QUANT | `salmon` | The same options, with 6 threads |
| tximport | `merge_counts` | The sum of reads per gene |

We left out FastQC, which doesn't change the reads. We didn't test the STAR part of the
pipeline.

## Repeat it

You need S3 access and machines with 32 GB of memory, because salmon uses about 18 GB
for the human genome. The reads and the reference are about 98 GB, in a public bucket
in `eu-west-1`. Run this from the root of the repository, on [an install on
AWS](../../README.md):

```sh
elrio pipelines add rnaseq ./tests/fixtures/rnaseq --version 1.0
elrio run rnaseq --workers \
  --samplesheet deploy/aws/runs/rnaseq-nfcore/samplesheet.8.csv \
  --genome s3://ngi-igenomes/igenomes/Homo_sapiens/Ensembl/GRCh37/Sequence/WholeGenomeFasta/genome.fa \
  --gtf s3://ngi-igenomes/igenomes/Homo_sapiens/Ensembl/GRCh37/Annotation/Genes/genes.gtf
```

`samplesheet.2.csv` has two of the samples, if you want a cheaper first try. That took
about two hours on AWS. `spec.json` is the pipeline as we ran it in October. The one in
`tests/fixtures/rnaseq` is the same pipeline, with the reference and the samplesheet
taken out so that you can give your own.

Then download the `counts.tsv` that `merge_counts` made, and nf-core's
`salmon.merged.gene_counts.tsv` and samplesheet for the same release from
`s3://nf-core-awsmegatests/rnaseq/`, and compare them:

```sh
python3 compare_nfcore.py counts.tsv salmon.merged.gene_counts.tsv samplesheet.csv
```
