"""Checks one sample's reads and counts them per gene.

    python check_reads.py <reads.fastq.gz> <genes.fa> <sample> <group> <counts.tsv> <qc.json>

A read belongs to the gene that most of its 20-base pieces match exactly;
a read that matches no gene is counted as unassigned. counts.tsv has one
row per gene: gene, sample, group and count. qc.json has the number of
reads, their mean quality, their GC content and the share assigned.
"""

import collections
import gzip
import json
import sys

K = 20

fastq, genes_fa, sample, group, counts_out, qc_out = sys.argv[1:7]

genes = {}
name = None
with open(genes_fa) as f:
    for line in f:
        line = line.strip()
        if line.startswith(">"):
            name = line[1:]
            genes[name] = ""
        elif name:
            genes[name] += line

index = {}
for g, s in genes.items():
    for i in range(len(s) - K + 1):
        index[s[i:i + K]] = g

counts = collections.Counter()
reads = unassigned = gc = bases = quality = 0
with gzip.open(fastq, "rt") as f:
    while True:
        head = f.readline()
        if not head:
            break
        read = f.readline().strip()
        f.readline()
        qual = f.readline().strip()
        reads += 1
        bases += len(read)
        gc += read.count("G") + read.count("C")
        quality += sum(ord(c) - 33 for c in qual)
        votes = collections.Counter(
            index[read[i:i + K]] for i in range(0, len(read) - K + 1, 5) if read[i:i + K] in index
        )
        if votes:
            counts[votes.most_common(1)[0][0]] += 1
        else:
            unassigned += 1

with open(counts_out, "w") as f:
    f.write("gene\tsample\tgroup\tcount\n")
    for g in genes:
        f.write(f"{g}\t{sample}\t{group}\t{counts[g]}\n")

with open(qc_out, "w") as f:
    json.dump(
        {
            "sample": sample,
            "group": group,
            "reads": reads,
            "mean_quality": round(quality / bases, 1) if bases else 0,
            "gc_percent": round(100 * gc / bases, 1) if bases else 0,
            "assigned_percent": round(100 * (reads - unassigned) / reads, 1) if reads else 0,
        },
        f,
        indent=2,
        sort_keys=True,
    )
    f.write("\n")
