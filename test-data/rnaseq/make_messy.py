"""Makes a second batch from this folder's samples, with the problems that real
batches have.

    python make_messy.py <out folder>

| Sample | What is wrong with it |
|---|---|
| control_1 | Nothing |
| control_2_swapped | Its two read files are in each other's place |
| control_1_again | The same reads as control_1, under another name |
| treated_1_cut_off | Its second file is cut off, as after a failed download |
"""

import pathlib
import shutil
import sys

here = pathlib.Path(__file__).resolve().parent
out = pathlib.Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)

rows = []
for sample, source, mates in [
    ("control_1", "control_1", (1, 2)),
    ("control_2_swapped", "control_2", (2, 1)),
    ("control_1_again", "control_1", (1, 2)),
    ("treated_1_cut_off", "treated_1", (1, 2)),
]:
    files = [f"{sample}_{n}.fastq.gz" for n in (1, 2)]
    for name, mate in zip(files, mates):
        shutil.copyfile(here / f"{source}_{mate}.fastq.gz", out / name)
    rows.append(",".join([sample, *files, "auto"]))

cut = out / "treated_1_cut_off_2.fastq.gz"
data = cut.read_bytes()
cut.write_bytes(data[:len(data) // 2])

(out / "samples.csv").write_text("\n".join(["sample,fastq_1,fastq_2,strandedness", *rows]) + "\n")
