"""Writes the report a person opens: each sample's checks, the genes that
changed between the groups, and the volcano plot, in one HTML page.

    python report.py <report.html> <de.tsv> <volcano.png> <qc.json>...
"""

import base64
import html
import json
import sys

out, de_tsv, plot, *qc_files = sys.argv[1:]

qc = sorted((json.load(open(p)) for p in qc_files), key=lambda q: q["sample"])
with open(de_tsv) as f:
    header = f.readline().rstrip("\n").split("\t")
    rows = [dict(zip(header, line.rstrip("\n").split("\t"))) for line in f]


def changed(r):
    return r["padj"] not in ("NA", "") and float(r["padj"]) < 0.05


hits = [r for r in rows if changed(r)]
with open(plot, "rb") as f:
    png = base64.b64encode(f.read()).decode()


def table(head, body):
    th = "".join(f"<th>{html.escape(h)}</th>" for h in head)
    tr = "".join("<tr>" + "".join(f"<td>{html.escape(str(c))}</td>" for c in r) + "</tr>" for r in body)
    return f"<table><thead><tr>{th}</tr></thead><tbody>{tr}</tbody></table>"


page = f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Expression report</title>
<style>
body {{ font-family: system-ui, sans-serif; margin: 2rem auto; max-width: 52rem; padding: 0 1rem; color: #1a1a1a; }}
table {{ border-collapse: collapse; margin: 1rem 0; }}
th, td {{ border-bottom: 1px solid #ddd; padding: .3rem .8rem; text-align: left; }}
img {{ max-width: 100%; }}
</style></head><body>
<h1>Expression report</h1>
<p>{len(qc)} samples, treated compared with control. {len(hits)} gene{"s" if len(hits) != 1 else ""} changed (adjusted p &lt; 0.05).</p>
<h2>Reads</h2>
{table(["Sample", "Group", "Reads", "Mean quality", "GC %", "Assigned %"],
       [[q["sample"], q["group"], q["reads"], q["mean_quality"], q["gc_percent"], q["assigned_percent"]] for q in qc])}
<h2>Genes that changed</h2>
{table(["Gene", "Mean count", "log2 fold change", "Adjusted p"],
       [[r["gene"], r["base_mean"], r["log2_fold_change"], r["padj"]] for r in hits]) if hits else "<p>None.</p>"}
<h2>Volcano plot</h2>
<img alt="Each gene's fold change against its p-value" src="data:image/png;base64,{png}">
</body></html>
"""
with open(out, "w") as f:
    f.write(page)
