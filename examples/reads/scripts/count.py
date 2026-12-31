import gzip, sys

reads, out = sys.argv[1], sys.argv[2]
with gzip.open(reads, "rt") as f:
    lines = sum(1 for _ in f)
with open(out, "w") as f:
    f.write(f"{lines // 4}\n")
