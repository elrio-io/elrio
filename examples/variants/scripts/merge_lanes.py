"""Merges a sample's aligned lanes into one sorted file, as samtools merge
does, with the sample's name in a first line, as a BAM's header holds it.

usage: merge_lanes.py <sample> <out.tsv> <lane.tsv>...
"""

import sys

sample, out_path, *lanes = sys.argv[1:]
rows = []
for path in lanes:
    for line in open(path):
        chrom, pos, read = line.rstrip("\n").split("\t")
        rows.append((chrom, int(pos), read))
rows.sort()
with open(out_path, "w") as out:
    out.write(f"#sample\t{sample}\n")
    for chrom, pos, read in rows:
        out.write(f"{chrom}\t{pos}\t{read}\n")
print(f"merged {len(lanes)} lanes, {len(rows)} reads", file=sys.stderr)
