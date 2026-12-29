# Do real tools give the same bytes twice?

elrio can reuse a step from an earlier run, and `elrio compare` shows what
differs between two runs. Both are less useful if a tool writes something
different every time. This experiment runs a small variant-calling pipeline
repeatedly to see which tools do that.

The pipeline trims reads with fastp, aligns them with bwa, sorts them with
samtools and calls variants with bcftools. The data is made up: a 20 kb genome
with 20 planted variants and 3,000 read pairs. fastp and bwa mem also run on
one thread, to see whether the thread count changes the output.

## What we found

| Step | Output | Same bytes on a rerun? | Same with 1 and 4 threads? |
|---|---|---|---|
| bwa index | index | yes | not tested |
| bwa mem | SAM | yes | the header differs, because it records `-t` |
| samtools sort and index | BAM and BAI | yes | not tested |
| fastp | trimmed reads | yes | the reads are the same, the compressed bytes differ |
| fastp | JSON report | yes | differs: one insert-size figure and the command |
| fastp | HTML report | no, it contains the time | |
| bcftools call | VCF | no, its header contains the time | not tested |
| bcftools call `--no-version` | VCF | yes | not tested |

Two things follow for anyone writing a pipeline:

- Give bcftools `--no-version`. Without it, two runs of the same data never
  match, and you can't tell a real difference from a new timestamp.
- Set the thread count as a parameter. elrio makes parameters part of a step's
  fingerprint, so a result made with 1 thread is never reused as one made with 4.
  Scripts can't read a step's CPU allowance, which stops this being forgotten.

fastp has no option to leave the time out of its HTML report, so the comparison
shows that file as different every time.

## On different machines

`reference/mac-arm64.json` has the fingerprints of the outputs from a Mac with
Apple Silicon, recorded on 2026-10-20. The same pipeline has since run on two
other machines:

| Date | Machine | Outputs that differ from the Mac's |
|---|---|---|
| 2026-10-20 | GitHub runner, AMD EPYC 7763 | the HTML reports |
| 2026-12-27 | cloud container, Intel Xeon 2.30 GHz | the HTML reports |

All three ran the same amd64 images, which the Mac ran under emulation. Native
arm64 images are not tested.

The data is tiny. A tool whose threads finish in a different order may only show
it on larger files: [salmon did, on real RNA-seq
data](../../deploy/aws/runs/rnaseq-nfcore/README.md).

## Run it yourself

You need elrio and Docker.

```sh
cd examples/determinism-survey
elrio pipelines new survey
elrio run spec.json --json > run.json
elrio run spec.json
elrio compare SURVEY-DRAFT-1 SURVEY-DRAFT-2
python3 compare.py reference/mac-arm64.json run.json
```

`elrio compare` checks your two runs against each other, and `compare.py` checks
your first run against the Mac's. The `Determinism survey` workflow does the
same on a GitHub runner when the pipeline changes. `make_data.py` makes the data
again from a fixed seed.
