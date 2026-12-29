"""Compares a `elrio run --json` report with a committed reference snapshot.

    python3 compare.py reference/mac-arm64.json run.json [differing.txt]

Prints a Markdown report. Writes `<step> <output> <digest>` for each
differing output to differing.txt (if given) so CI can export the bytes.
Exits 1 if any output differs. The plan and task hashes are shown but not
judged, because they also change when elrio's way of hashing does.
"""

import json
import sys

# Outputs known to differ on every run (see README.md); reported, not failed.
KNOWN = {("fastp", "html"), ("fastp_t1", "html")}

ref = json.load(open(sys.argv[1]))
run = json.load(open(sys.argv[2]))
diff_path = sys.argv[3] if len(sys.argv) > 3 else None

lines = [f"Reference: {ref['machine']} (docker {ref['docker']})", ""]
ok = True
same_plan = ref["plan_hash"] == run["plan_hash"]
lines.append(f"Plan hash: {'same' if same_plan else 'other'} (`{run['plan_hash'][:16]}…`)")
lines += ["", "| Step | Task hash | Output | Bytes |", "|---|---|---|---|"]
differing = []
for step, r in sorted(ref["steps"].items()):
    cur = run["steps"].get(step, {})
    same_task = cur.get("task_hash") == r["task_hash"]
    for out, digest in sorted(r["outputs"].items()):
        got = cur.get("outputs", {}).get(out)
        same = got == digest
        known = (step, out) in KNOWN
        ok &= same or known
        if not same and got:
            differing.append(f"{step} {out} {got}")
        verdict = "same" if same else ("differs (known: timestamp)" if known else "DIFFERS")
        lines.append(f"| {step} | {'same' if same_task else 'other'} | {out} | {verdict} |")

print("\n".join(lines))
if diff_path:
    open(diff_path, "w").write("".join(d + "\n" for d in differing))
sys.exit(0 if ok else 1)
