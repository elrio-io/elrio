"""Makes pipeline A's synthetic data, with known answers.

100 made-up genes, each a random 60-base sequence (data/genes.fa), and six
samples of single-end reads (data/<sample>.fastq.gz): three control, three
treated. Each gene's read count in each sample is drawn from a negative
binomial around its mean; in the treated samples GENE003's mean is 4 times
higher and GENE007's 4 times lower. Nothing else changes. Every read is a
50-base window of its gene, with a few sequencing errors.

The same seed always gives the same files: python3 make_data.py
"""

import gzip
import os
import random

SEED = 20261218
GENES = 100
LENGTH = 60
READ = 50
UP, DOWN = "GENE003", "GENE007"
SAMPLES = [("ctrl_1", "control"), ("ctrl_2", "control"), ("ctrl_3", "control"),
           ("treat_1", "treated"), ("treat_2", "treated"), ("treat_3", "treated")]

rng = random.Random(SEED)
here = os.path.dirname(os.path.abspath(__file__))
data = os.path.join(here, "data")
os.makedirs(data, exist_ok=True)


def seq(n):
    return "".join(rng.choice("ACGT") for _ in range(n))


genes = {f"GENE{i:03d}": seq(LENGTH) for i in range(1, GENES + 1)}
with open(os.path.join(data, "genes.fa"), "w") as f:
    for name, s in genes.items():
        f.write(f">{name}\n{s}\n")

# Each gene's mean count, between 20 and 400; dispersion 0.05.
means = {g: rng.randint(20, 400) for g in genes}
DISPERSION = 0.05


def nb(mean):
    """A negative binomial draw, as a gamma-Poisson mixture."""
    shape = 1 / DISPERSION
    lam = rng.gammavariate(shape, mean / shape)
    # Poisson by counting exponential arrivals.
    n, t = 0, rng.expovariate(1.0)
    while t < lam:
        n += 1
        t += rng.expovariate(1.0)
    return n


def error(base):
    return rng.choice([b for b in "ACGT" if b != base])


with open(os.path.join(data, "samples.csv"), "w") as sheet:
    sheet.write("sample,group,fastq\n")
    for sample, group in SAMPLES:
        reads = []
        for g, s in genes.items():
            mean = means[g]
            if group == "treated" and g == UP:
                mean *= 4
            if group == "treated" and g == DOWN:
                mean /= 4
            for _ in range(nb(mean)):
                start = rng.randint(0, LENGTH - READ)
                r = list(s[start:start + READ])
                # About one read in five has one error.
                if rng.random() < 0.2:
                    i = rng.randrange(READ)
                    r[i] = error(r[i])
                reads.append("".join(r))
        rng.shuffle(reads)
        path = os.path.join(data, f"{sample}.fastq.gz")
        # mtime=0, so the file's bytes depend only on the seed.
        with open(path, "wb") as raw, gzip.GzipFile(fileobj=raw, mode="wb", mtime=0, filename="") as f:
            for i, r in enumerate(reads, 1):
                f.write(f"@{sample}.{i}\n{r}\n+\n{'I' * READ}\n".encode())
        sheet.write(f"{sample},{group},{sample}.fastq.gz\n")
        print(f"{sample}: {len(reads)} reads")
