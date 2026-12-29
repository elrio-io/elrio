"""Aligns one lane's reads to the genome: a toy aligner, standing in for bwa.

Each read is placed where one of its 16-base pieces occurs exactly once in
the genome, if the whole read then differs in at most 3 bases. It writes
one line per placed read: chromosome, 1-based start and sequence, sorted.

usage: align.py <genome.fa> <out.tsv> <reads.fastq.gz>...
"""

import gzip
import sys

K = 16
MAX_MISMATCHES = 3


def read_fasta(path):
    seqs, name = {}, None
    for line in open(path):
        line = line.strip()
        if line.startswith(">"):
            name = line[1:].split()[0]
            seqs[name] = []
        elif name:
            seqs[name].append(line.upper())
    return {n: "".join(s) for n, s in seqs.items()}


genome_path, out_path, *fastqs = sys.argv[1:]
genome = read_fasta(genome_path)
index = {}
for chrom, seq in genome.items():
    for i in range(len(seq) - K + 1):
        index.setdefault(seq[i:i + K], []).append((chrom, i))

placed, unplaced = [], 0
for path in fastqs:
    with gzip.open(path, "rt") as f:
        while True:
            header = f.readline()
            if not header:
                break
            read = f.readline().strip()
            f.readline()
            f.readline()
            hit = None
            for offset in range(0, len(read) - K + 1, K):
                spots = index.get(read[offset:offset + K], [])
                if len(spots) != 1:
                    continue
                chrom, at = spots[0]
                start = at - offset
                ref = genome[chrom][start:start + len(read)]
                if start < 0 or len(ref) != len(read):
                    continue
                if sum(a != b for a, b in zip(read, ref)) <= MAX_MISMATCHES:
                    hit = (chrom, start + 1, read)
                    break
            if hit:
                placed.append(hit)
            else:
                unplaced += 1

placed.sort()
with open(out_path, "w") as out:
    for chrom, pos, read in placed:
        out.write(f"{chrom}\t{pos}\t{read}\n")
print(f"placed {len(placed)} reads, {unplaced} not placed", file=sys.stderr)
