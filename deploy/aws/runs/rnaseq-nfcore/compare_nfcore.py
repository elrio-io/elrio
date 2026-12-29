"""Compares our salmon counts with nf-core/rnaseq's published results for the
same samples.

Usage:
  python3 compare_nfcore.py <our counts.tsv> <nf-core salmon.merged.gene_counts.tsv> <nf-core samplesheet.csv>

Ours: a table of counts from merge_counts.py, one row per gene and one column
per sample, named by run accession (SRX..._T1). Theirs: gene x sample counts,
samples named by cell line (GM12878_REP1, ...). The samplesheet maps one to the
other through the FASTQ file names. Genes are joined on the Ensembl gene ID
without its version.
"""

import csv
import math
import re
import sys


def ranks(xs):
    order = sorted(range(len(xs)), key=lambda i: xs[i])
    r = [0.0] * len(xs)
    i = 0
    while i < len(order):
        j = i
        while j + 1 < len(order) and xs[order[j + 1]] == xs[order[i]]:
            j += 1
        for k in range(i, j + 1):
            r[order[k]] = (i + j) / 2
        i = j + 1
    return r


def pearson(a, b):
    n = len(a)
    ma, mb = sum(a) / n, sum(b) / n
    cov = sum((x - ma) * (y - mb) for x, y in zip(a, b))
    va = sum((x - ma) ** 2 for x in a)
    vb = sum((y - mb) ** 2 for y in b)
    return cov / math.sqrt(va * vb) if va and vb else float("nan")


def ours_by_gene(path):
    """{sample: {gene: count}} from our table."""
    with open(path) as f:
        rows = csv.reader(f, delimiter="\t")
        header = next(rows)
        samples = header[1:]
        genes = {s: {} for s in samples}
        for row in rows:
            fields = row[0].split("|")
            gene = fields[1] if len(fields) > 1 else row[0]
            gene = gene.split(".")[0]
            for s, v in zip(samples, row[1:]):
                genes[s][gene] = genes[s].get(gene, 0.0) + float(v)
    return genes


def theirs_by_gene(path):
    with open(path) as f:
        rows = csv.reader(f, delimiter="\t")
        header = next(rows)
        samples = header[2:]
        genes = {s: {} for s in samples}
        for row in rows:
            gene = row[0].split(".")[0]
            for s, v in zip(samples, row[2:]):
                genes[s][gene] = float(v)
    return genes


def accession_to_name(samplesheet):
    out = {}
    with open(samplesheet) as f:
        for row in csv.DictReader(f):
            m = re.search(r"(SRX\d+_T\d+)_1\.fastq", row["fastq_1"])
            if m:
                out[m.group(1)] = row["sample"]
    return out


def main():
    ours = ours_by_gene(sys.argv[1])
    theirs = theirs_by_gene(sys.argv[2])
    names = accession_to_name(sys.argv[3])
    pairs = [(a, names[a]) for a in sorted(ours) if names.get(a) in theirs]
    if not pairs:
        sys.exit("no samples in common")
    shared = sorted(set(next(iter(ours.values()))) & set(next(iter(theirs.values()))))
    print(f"genes: ours {len(next(iter(ours.values())))}, theirs {len(next(iter(theirs.values())))}, shared {len(shared)}")
    print()
    print(f"{'ours':<15} {'theirs':<14} {'reads ours':>11} {'reads theirs':>12} {'pearson log':>11} {'spearman':>9} {'within 2x':>9} {'identical':>9} {'within 1':>9}")
    for a, t in pairs:
        x = [ours[a][g] for g in shared]
        y = [theirs[t][g] for g in shared]
        lx = [math.log1p(v) for v in x]
        ly = [math.log1p(v) for v in y]
        expressed = [(u, v) for u, v in zip(x, y) if u >= 10 and v >= 10]
        within = sum(1 for u, v in expressed if 0.5 <= u / v <= 2) / max(len(expressed), 1)
        # Identical means the same to three decimals, which is what salmon prints.
        identical = sum(1 for u, v in zip(x, y) if abs(u - v) < 0.001) / len(shared)
        within_one = sum(1 for u, v in zip(x, y) if abs(u - v) <= 1) / len(shared)
        print(
            f"{a:<15} {t:<14} {sum(x) / 1e6:>10.1f}M {sum(y) / 1e6:>11.1f}M "
            f"{pearson(lx, ly):>11.4f} {pearson(ranks(x), ranks(y)):>9.4f} {within:>8.1%} "
            f"{identical:>9.1%} {within_one:>9.2%}"
        )

    # Identity check: each of our samples should match its own counterpart best.
    print()
    print("best-matching nf-core sample for each of ours (log-count Pearson):")
    logs_theirs = {t: [math.log1p(theirs[t][g]) for g in shared] for t in theirs}
    ok = True
    for a, t in pairs:
        la = [math.log1p(ours[a][g]) for g in shared]
        best = max(logs_theirs, key=lambda s: pearson(la, logs_theirs[s]))
        flag = "ok" if best == t else "MISMATCH"
        ok &= best == t or best.split("_")[0] == t.split("_")[0]
        print(f"  {a:<15} -> {best:<14} (expected {t}) {flag}")
    print()
    print("cell lines matched" if ok else "WARNING: some samples matched another cell line")

    # The largest disagreements among well-expressed genes, for a look.
    a, t = pairs[0]
    diffs = sorted(
        ((math.log2((ours[a][g] + 1) / (theirs[t][g] + 1)), g) for g in shared if max(ours[a][g], theirs[t][g]) >= 100),
        key=lambda d: -abs(d[0]),
    )[:10]
    print()
    print(f"largest log2 differences in {a} ({t}), genes with >=100 reads:")
    for d, g in diffs:
        print(f"  {g}  ours {ours[a][g]:>10.0f}  theirs {theirs[t][g]:>10.0f}  log2 {d:+.2f}")


if __name__ == "__main__":
    main()
