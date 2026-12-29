"""Generates the survey's synthetic inputs deterministically.

A random 20 kb reference, a sample genome with 20 known SNPs, and ~30x
2x100 bp paired-end reads with a 0.5% error rate. gzip files are written
with mtime=0 so the inputs themselves are reproducible.

    python3 make_data.py   # writes data/
"""

import gzip
import random

SEED = 20261020
GENOME = 20_000
SNPS = 20
PAIRS = 3_000
READ = 100
INSERT = 300
ERROR = 0.005

rng = random.Random(SEED)
ref = "".join(rng.choice("ACGT") for _ in range(GENOME))

sample = list(ref)
snps = sorted(rng.sample(range(500, GENOME - 500), SNPS))
for pos in snps:
    sample[pos] = rng.choice([b for b in "ACGT" if b != ref[pos]])
sample = "".join(sample)

COMP = str.maketrans("ACGT", "TGCA")


def mutate(seq):
    return "".join(rng.choice("ACGT".replace(b, "")) if rng.random() < ERROR else b for b in seq)


def fastq(name, seq):
    return f"@{name}\n{seq}\n+\n{'I' * len(seq)}\n"


r1, r2 = [], []
for i in range(PAIRS):
    start = rng.randrange(0, GENOME - INSERT)
    frag = sample[start : start + INSERT]
    r1.append(fastq(f"read{i}/1", mutate(frag[:READ])))
    r2.append(fastq(f"read{i}/2", mutate(frag[-READ:].translate(COMP)[::-1])))


def write_gz(path, text):
    with open(path, "wb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=0, filename="") as gz:
        gz.write(text.encode())


with open("data/ref.fa", "w") as f:
    f.write(">chr1\n")
    for i in range(0, GENOME, 60):
        f.write(ref[i : i + 60] + "\n")
write_gz("data/reads_1.fq.gz", "".join(r1))
write_gz("data/reads_2.fq.gz", "".join(r2))
with open("data/truth_snps.tsv", "w") as f:
    f.write("pos\tref\talt\n")
    for pos in snps:
        f.write(f"{pos + 1}\t{ref[pos]}\t{sample[pos]}\n")
