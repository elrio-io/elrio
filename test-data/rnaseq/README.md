# Made-up RNA-seq samples with known answers

Four small samples whose right answer is known: the number of reads that was made from each
gene. We use them to check the [RNA-seq pipeline](../../docs/rnaseq.md), and you can use them
to check any other.

| File | What it is |
|---|---|
| `control_1` to `treated_2` | 75,000 pairs of 100-base reads for each sample, from a reverse-stranded library |
| `samples.csv` | The samplesheet |
| `genome.fa.gz` | Human chromosome 22 (GRCh38) |
| `genes.gtf.gz` | The genes on it, from Ensembl release 115, with the transcripts in GENCODE's basic set |
| `truth.tsv` | How many read pairs were made from each gene in each sample |
| `changed_genes.tsv` | The 20 genes that differ: 10 are four times higher in the treated samples, and 10 four times lower |

The reads have sequencing errors, and the shortest fragments end in Illumina adapters. In
other ways they are cleaner than real reads: all come from protein-coding transcripts, none
from unspliced RNA, ribosomal RNA or another species.

## A batch with problems

```sh
python3 test-data/rnaseq/make_messy.py messy
```

This writes a folder with four samples: a good one, one whose two read files have changed
places, one that is a copy of the first under another name, and one with a file that was cut
off. Run the pipeline on `messy/samples.csv` to see what each looks like. The cut-off file
stops its sample, with "Your file is probably truncated" in the `fastqc` step's log. Take
that row out of the samplesheet to see the others:

- The swapped sample gets the right counts, because salmon works out the strand of each
  sample. In `samples.tsv` it is `forward` where the others are `reverse`.
- The copy isn't reported. It has exactly the same number of reads as `control_1`, and
  nearly the same counts.

## How it was made

[make_data.py](make_data.py) makes every file here from two files of [Ensembl release
115](https://ftp.ensembl.org/pub/release-115/), and gives the same files each time. It takes
about half a minute:

```sh
python3 test-data/rnaseq/make_data.py \
  Homo_sapiens.GRCh38.dna.chromosome.22.fa.gz Homo_sapiens.GRCh38.115.gtf.gz new-folder
```

No person's reads are in it. The genome and the genes are Ensembl's, which [puts no
restrictions on their use](https://www.ensembl.org/info/about/legal/disclaimer.html).
