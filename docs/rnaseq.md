# Count genes in RNA-seq samples

elrio comes with an RNA-seq pipeline. It takes the FASTQ files of your samples and gives you
a table of how many reads each gene has, ready for a comparison with DESeq2 or a similar
tool, and a report on the quality of the reads.

This page starts with a small test that takes about ten minutes, most of it a download.
Then it shows how to use your own samples.

## What you need

- elrio and the `elrio` folder from [Run your first pipeline](first-pipeline.md). If you
  got the folder before this pipeline was in it, run `git pull` there.
- Docker, running
- About 5 GB of free disk space for the test

The test uses little memory. [Your own human samples](#memory) need a computer with
32 GB.

## 1. Add the pipeline

In the `elrio` folder, run:

```sh
elrio pipelines add rnaseq ./pipelines/rnaseq --version 1.0
```

The first time, this downloads the tools and builds two containers. That takes a few minutes.

## 2. Run it on the test samples

The folder `test-data/rnaseq` has two control and two treated samples. We made their reads
from the genes of human chromosome 22, so we know how many each gene should get.

```sh
elrio run rnaseq \
  --samplesheet test-data/rnaseq/samples.csv \
  --genome test-data/rnaseq/genome.fa.gz \
  --gtf test-data/rnaseq/genes.gtf.gz
```

elrio warns that `salmon` and `salmon_index` ask for more memory than Docker has. You can
ignore that here: the numbers are for a whole human genome, and one chromosome needs less
than 1 GB.

After a minute or two you should see this:

```
run RNASEQ-1  plan 107a2ad7…
  fastqc[control_1]    committed  executed
  fastqc[control_2]    committed  executed
  …
  trim[treated_2]      committed  executed
Succeeded
```

## 3. Look at the results

Run `elrio serve`, open http://127.0.0.1:8080 and click the run. **End results** has four
files:

| File | What is in it |
|---|---|
| `gene_counts.tsv` | How many reads each gene has in each sample |
| `gene_tpm.tsv` | The same, adjusted for the length of the gene and the number of reads in the sample (TPM) |
| `samples.tsv` | For each sample, how many reads it had, how many were counted, and which strand they come from |
| `multiqc_report.html` | Charts of the quality of the reads, made by MultiQC |

Open `gene_counts.tsv` and find MAPK8IP2, the first gene. It has 9, 14, 12 and 10 reads.
Those are the numbers in `test-data/rnaseq/truth.tsv`, which says how many we made.

Most genes are as close as that. Of those with at least 50 reads, about 97 in 100 are within
5% of the true number. The rest are mostly genes that share their sequence with another
gene, such as RIMBP3 and RIMBP3B, so nobody can tell for certain which one a read came from.

## Use your own samples

### The samplesheet

Make a CSV file with these four columns:

```
sample,fastq_1,fastq_2,strandedness
liver_1,liver_1_R1.fastq.gz,liver_1_R2.fastq.gz,auto
liver_2,liver_2_L001_R1.fastq.gz,liver_2_L001_R2.fastq.gz,auto
liver_2,liver_2_L002_R1.fastq.gz,liver_2_L002_R2.fastq.gz,auto
```

- The files must be compressed, `.fastq.gz`. Their paths start from the samplesheet's folder.
- For single-end reads, leave `fastq_2` empty.
- A sample from several lanes gets a row for each, with the same name.
- `strandedness` says which strand of the RNA the first read comes from. Write `auto`, and
  salmon works it out for each sample. If you know it, you can write `reverse`, `forward` or
  `unstranded`. **A wrong one loses most of the reads without an error.** When we wrote
  `forward` for a `reverse` sample, 3% of its reads were counted.

### The genome and its genes

You need the genome as FASTA and its genes as GTF, both from the same source, because
sources name the chromosomes differently. For human samples, Ensembl has them:

```sh
curl -O https://ftp.ensembl.org/pub/release-115/fasta/homo_sapiens/dna/Homo_sapiens.GRCh38.dna.primary_assembly.fa.gz
curl -O https://ftp.ensembl.org/pub/release-115/gtf/homo_sapiens/Homo_sapiens.GRCh38.115.gtf.gz
```

You don't have to unpack them. Then run the pipeline as in step 2, with your three files.

### Memory

salmon used about 18 GB for the human genome when we ran it on AWS, so use a computer with
32 GB, or [elrio on AWS](../deploy/aws/README.md). On a Mac, also give Docker 24 GB in
Docker Desktop's settings, under **Resources**. A smaller genome, such as that of yeast,
needs much less.

### Check the result

Open `samples.tsv` before you use the counts.

| You see | What it can mean |
|---|---|
| A sample with a low `counted_percent` | The wrong `strandedness` or the wrong species, or a sample with much RNA that isn't from genes |
| One sample `forward` where the others are `reverse` | Its two read files have changed places. With `auto`, its counts are still right |
| Two samples with exactly the same number of reads | The same files under two names |

## What the pipeline does

| Step | Runs | What it does |
|---|---|---|
| `filter_gtf` | Once | Keeps the genes that are on the genome's chromosomes |
| `transcripts` | Once | Writes the sequence of each transcript, with gffread |
| `salmon_index` | Once | Prepares those sequences for salmon |
| `fastqc` | Once per sample | Checks the quality of the reads, with FastQC |
| `trim` | Once per sample | Cuts off adapters and bad ends, with Trim Galore |
| `salmon` | Once per sample | Finds which gene each read comes from |
| `merge_counts` | Once | Puts the samples in one table |
| `multiqc` | Once | Writes the report |

It follows the salmon route of [nf-core/rnaseq](https://nf-co.re/rnaseq) 3.26.0, with the
same versions of salmon and Trim Galore. An earlier version of it [gave the same counts as
nf-core](../deploy/aws/runs/rnaseq-nfcore/README.md) on 8 human samples, to within one read
for 99.9% of the genes. It has no alignment with STAR, and doesn't compare groups of samples.
For a comparison, see the R script in [Run your first pipeline](first-pipeline.md).

The files are in
[pipelines/rnaseq](https://github.com/elrio-io/elrio/tree/main/pipelines/rnaseq). You can
[change them](change-a-pipeline.md) like any other pipeline.
