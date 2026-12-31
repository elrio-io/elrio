import sys
from pathlib import Path

out, files = sys.argv[1], sys.argv[2:]
with open(out, "w") as f:
    f.write("sample\treads\n")
    for name in files:
        f.write(f"{Path(name).stem}\t{Path(name).read_text().strip()}\n")
