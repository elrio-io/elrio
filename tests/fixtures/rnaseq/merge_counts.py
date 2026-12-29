"""Merges per-sample salmon quant.sf files into transcript x sample matrices.

Usage: python3 merge_counts.py <dir with <sample>.sf files> <out dir>
Writes tpm.tsv and counts.tsv (NumReads), samples in sorted order.
"""

import pathlib
import sys

src, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
samples = sorted(p.stem for p in src.glob("*.sf"))
tpm, counts, names = {}, {}, None
for s in samples:
    rows = [line.rstrip("\n").split("\t") for line in (src / f"{s}.sf").open()][1:]
    order = [r[0] for r in rows]
    if names is None:
        names = order
    assert order == names, f"{s}: transcript order differs"
    tpm[s] = [r[3] for r in rows]
    counts[s] = [r[4] for r in rows]
out.mkdir(parents=True, exist_ok=True)
for fname, table in [("tpm.tsv", tpm), ("counts.tsv", counts)]:
    with (out / fname).open("w") as f:
        f.write("transcript\t" + "\t".join(samples) + "\n")
        for i, name in enumerate(names):
            f.write(name + "\t" + "\t".join(table[s][i] for s in samples) + "\n")
