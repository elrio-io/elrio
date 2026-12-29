"""Converts somatic VCFs to one MAF table, as vcf2maf does, naming the gene
each variant falls in from a table of genes. Rows follow the VCFs' order.

usage: vcf_to_maf.py <genes.tsv> <out.maf> <calls.vcf>...
"""

import sys

genes_path, out_path, *vcfs = sys.argv[1:]
genes = []
with open(genes_path) as f:
    next(f)
    for line in f:
        gene, chrom, start, end = line.rstrip("\n").split("\t")
        genes.append((gene, chrom, int(start), int(end)))

COLUMNS = ["Hugo_Symbol", "Chromosome", "Start_Position", "End_Position",
           "Variant_Type", "Reference_Allele", "Tumor_Seq_Allele2",
           "Tumor_Sample_Barcode", "Matched_Norm_Sample_Barcode",
           "t_depth", "t_ref_count", "t_alt_count", "n_depth", "n_ref_count",
           "n_alt_count"]
rows = []
for path in vcfs:
    tumour = normal = None
    for line in open(path):
        if line.startswith("##"):
            continue
        f = line.rstrip("\n").split("\t")
        if line.startswith("#"):
            tumour, normal = f[9], f[10]
            continue
        chrom, pos, ref, alt = f[0], int(f[1]), f[3], f[4]
        (t_ad, t_dp), (n_ad, n_dp) = (s.split(":") for s in f[9:11])
        t_ref, t_alt = t_ad.split(",")
        n_ref, n_alt = n_ad.split(",")
        gene = next((g for g, c, s, e in genes if c == chrom and s <= pos <= e), "Unknown")
        rows.append([gene, chrom, pos, pos, "SNP", ref, alt, tumour, normal,
                     t_dp, t_ref, t_alt, n_dp, n_ref, n_alt])
with open(out_path, "w") as out:
    out.write("\t".join(COLUMNS) + "\n")
    for r in rows:
        out.write("\t".join(map(str, r)) + "\n")
print(f"{len(rows)} variants", file=sys.stderr)
