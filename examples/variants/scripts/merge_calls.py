"""Merges a tumour's per-chromosome calls into one VCF, in the order given,
as bcftools concat does: the first file's header, without its one contig
line, then every file's contig line and records.

usage: merge_calls.py <out.vcf> <part.vcf>...
"""

import sys

out_path, *parts = sys.argv[1:]
header, contigs, records = [], [], []
for k, path in enumerate(parts):
    for line in open(path):
        if line.startswith("##contig="):
            contigs.append(line)
        elif line.startswith("#"):
            if k == 0:
                header.append(line)
        else:
            records.append(line)
with open(out_path, "w") as out:
    out.writelines(header[:-1] + contigs + header[-1:] + records)
print(f"merged {len(parts)} parts, {len(records)} variants", file=sys.stderr)
