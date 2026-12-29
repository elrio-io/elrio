"""Makes pipeline B's synthetic data, with known answers.

A made-up genome of three chromosomes of 2,000 bases each (data/genome.fa),
the genes on it (data/genes.tsv), the chromosomes to call on
(data/chromosomes.csv), and single-end reads for two patients, each with a
normal and a tumour sample (data/<sample>_<lane>.fastq.gz). Tumours were
sequenced over two lanes, normals over one.

Each patient carries one inherited variant, in both their samples, which
must not be reported. Each tumour carries somatic variants, in half its
reads, which must be:

    T1: chr1:500 and chr2:1200
    T2: chr3:300

Reads are 50-base windows of the genome at 30-fold coverage, with a few
sequencing errors. The same seed always gives the same files:
python3 make_data.py
"""

import csv
import gzip
import os
import random

SEED = 20261221
CHROMS = ["chr1", "chr2", "chr3"]
LENGTH = 2000
READ = 50
COVERAGE = 30
ERROR = 0.002
GENES = [("GENE_A", "chr1", 400, 600), ("GENE_B", "chr2", 1100, 1300),
         ("GENE_C", "chr3", 200, 400), ("GENE_D", "chr3", 1500, 1700)]
# patient, sample, status (0 normal, 1 tumour), lanes
SAMPLES = [("P1", "N1", "0", ["L001"]), ("P1", "T1", "1", ["L001", "L002"]),
           ("P2", "N2", "0", ["L001"]), ("P2", "T2", "1", ["L001", "L002"])]
GERMLINE = {"P1": [("chr1", 800)], "P2": [("chr2", 1500)]}
SOMATIC = {"T1": [("chr1", 500), ("chr2", 1200)], "T2": [("chr3", 300)]}

rng = random.Random(SEED)
here = os.path.dirname(os.path.abspath(__file__))
data = os.path.join(here, "data")
os.makedirs(data, exist_ok=True)

genome = {c: "".join(rng.choice("ACGT") for _ in range(LENGTH)) for c in CHROMS}


def alt_of(ref):
    """A fixed other base, so the answer does not depend on the seed's draw."""
    return {"A": "T", "C": "G", "G": "C", "T": "A"}[ref]


def mutated(chrom, sites):
    seq = list(genome[chrom])
    for c, pos in sites:
        if c == chrom:
            seq[pos - 1] = alt_of(seq[pos - 1])
    return "".join(seq)


with open(os.path.join(data, "genome.fa"), "w") as f:
    for c in CHROMS:
        f.write(f">{c}\n")
        for i in range(0, LENGTH, 60):
            f.write(genome[c][i:i + 60] + "\n")

with open(os.path.join(data, "genes.tsv"), "w") as f:
    f.write("gene\tchrom\tstart\tend\n")
    for g in GENES:
        f.write("\t".join(map(str, g)) + "\n")

with open(os.path.join(data, "chromosomes.csv"), "w") as f:
    f.write("chrom\n")
    for c in CHROMS:
        f.write(c + "\n")

rows = []
for patient, sample, status, lanes in SAMPLES:
    # The inherited variant is on one of the two copies of each chromosome.
    # In a tumour, the somatic variants arose on that same copy, so each is
    # in about half the reads too.
    plain = {c: mutated(c, []) for c in CHROMS}
    other = {c: mutated(c, GERMLINE[patient] + SOMATIC.get(sample, [])) for c in CHROMS}
    n = LENGTH * len(CHROMS) * COVERAGE // READ
    reads = []
    for i in range(n):
        chrom = rng.choice(CHROMS)
        start = rng.randrange(LENGTH - READ + 1)
        source = plain if rng.random() < 0.5 else other
        seq = list(source[chrom][start:start + READ])
        for j in range(READ):
            if rng.random() < ERROR:
                seq[j] = rng.choice([b for b in "ACGT" if b != seq[j]])
        reads.append((f"{sample}.{i}", "".join(seq)))
    per_lane = len(reads) // len(lanes) + 1
    for k, lane in enumerate(lanes):
        name = f"{sample}_{lane}.fastq.gz"
        with open(os.path.join(data, name), "wb") as raw:
            with gzip.GzipFile(fileobj=raw, mode="wb", mtime=0) as gz:
                for rid, seq in reads[k * per_lane:(k + 1) * per_lane]:
                    gz.write(f"@{rid}\n{seq}\n+\n{'I' * READ}\n".encode())
        rows.append({"patient": patient, "status": status, "sample": sample,
                     "lane": lane, "fastq": name})

with open(os.path.join(data, "samples.csv"), "w", newline="") as f:
    w = csv.DictWriter(f, fieldnames=["patient", "status", "sample", "lane", "fastq"])
    w.writeheader()
    w.writerows(rows)
