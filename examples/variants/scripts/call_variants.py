"""Calls somatic variants on one chromosome of a tumour against its normal:
a toy caller, standing in for Mutect2 or Strelka.

At each position it counts each base in the tumour's and the normal's
reads. A position is reported when the tumour has at least 10 reads there,
at least 5 of them with the same other base, making at least 20% of them,
and the normal has at least 8 reads there with that base in at most 5%.
An inherited variant is in the normal too, so it is not reported.

Each sample's name is taken from its file's first line.

usage: call_variants.py <genome.fa> <chrom> <tumour.tsv> <normal.tsv> <out.vcf>
"""

import sys

genome_path, chrom, t_path, n_path, out_path = sys.argv[1:]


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


def pileup(path):
    """The sample's name, and its base counts at each position."""
    counts, name = {}, None
    for line in open(path):
        if line.startswith("#sample\t"):
            name = line.rstrip("\n").split("\t")[1]
            continue
        c, pos, read = line.rstrip("\n").split("\t")
        if c != chrom:
            continue
        for i, base in enumerate(read):
            at = counts.setdefault(int(pos) + i, {})
            at[base] = at.get(base, 0) + 1
    return name, counts


ref_seq = read_fasta(genome_path)[chrom]
(t_name, tumour), (n_name, normal) = pileup(t_path), pileup(n_path)
calls = []
for pos in sorted(tumour):
    ref = ref_seq[pos - 1]
    t = tumour[pos]
    n = normal.get(pos, {})
    t_depth, n_depth = sum(t.values()), sum(n.values())
    if t_depth < 10 or n_depth < 8:
        continue
    alt, alt_count = max(((b, c) for b, c in t.items() if b != ref),
                         key=lambda x: (x[1], x[0]), default=(None, 0))
    if alt is None or alt_count < 5 or alt_count * 5 < t_depth:
        continue
    if n.get(alt, 0) * 20 > n_depth:
        continue
    calls.append((pos, ref, alt, t.get(ref, 0), alt_count, t_depth,
                  n.get(ref, 0), n.get(alt, 0), n_depth))

with open(out_path, "w") as out:
    out.write("##fileformat=VCFv4.2\n##source=toy_caller\n")
    out.write(f"##contig=<ID={chrom},length={len(ref_seq)}>\n")
    out.write('##FORMAT=<ID=AD,Number=R,Type=Integer,Description="Reads with each allele">\n')
    out.write('##FORMAT=<ID=DP,Number=1,Type=Integer,Description="Read depth">\n')
    out.write(f"#CHROM\tPOS\tID\tREF\tALT\tQUAL\tFILTER\tINFO\tFORMAT\t{t_name}\t{n_name}\n")
    for pos, ref, alt, tr, ta, td, nr, na, nd in calls:
        out.write(f"{chrom}\t{pos}\t.\t{ref}\t{alt}\t.\tPASS\tSOMATIC\tAD:DP\t"
                  f"{tr},{ta}:{td}\t{nr},{na}:{nd}\n")
print(f"{chrom}: {len(calls)} somatic variants", file=sys.stderr)
