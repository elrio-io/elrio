# Compares expression between the treated and control groups, over every
# sample, with DESeq2.
#
#     Rscript compare_groups.R <de.tsv> <volcano.png> <counts.tsv>...
#
# Each counts file has gene, sample, group and count. de.tsv has, per gene,
# its mean count, log2 fold change (treated over control) and adjusted
# p-value, most changed first. The volcano plot marks genes with an
# adjusted p-value under 0.05.

suppressPackageStartupMessages({
  library(DESeq2)
  library(ggplot2)
})

args <- commandArgs(trailingOnly = TRUE)
de_out <- args[1]
plot_out <- args[2]
files <- args[-(1:2)]

long <- do.call(rbind, lapply(files, read.delim, stringsAsFactors = FALSE))
samples <- unique(long[, c("sample", "group")])
samples <- samples[order(samples$sample), ]
counts <- xtabs(count ~ gene + sample, data = long)
counts <- matrix(as.integer(counts), nrow = nrow(counts), dimnames = dimnames(counts))
counts <- counts[, samples$sample]

coldata <- data.frame(row.names = samples$sample,
                      group = factor(samples$group, levels = c("control", "treated")))
dds <- DESeqDataSetFromMatrix(counts, coldata, design = ~ group)
dds <- DESeq(dds, quiet = TRUE)
res <- as.data.frame(results(dds, contrast = c("group", "treated", "control")))
res$gene <- rownames(res)
res <- res[order(res$padj, -abs(res$log2FoldChange)), ]

out <- data.frame(gene = res$gene,
                  base_mean = round(res$baseMean, 2),
                  log2_fold_change = round(res$log2FoldChange, 3),
                  padj = signif(res$padj, 4))
write.table(out, de_out, sep = "\t", quote = FALSE, row.names = FALSE)

res$changed <- !is.na(res$padj) & res$padj < 0.05
p <- ggplot(res, aes(log2FoldChange, -log10(pvalue), colour = changed)) +
  geom_point() +
  scale_colour_manual(values = c(`FALSE` = "grey60", `TRUE` = "firebrick")) +
  labs(x = "log2 fold change, treated over control", y = "-log10 p-value",
       colour = "adjusted p < 0.05") +
  theme_minimal()
ggsave(plot_out, p, width = 6, height = 4, dpi = 100)
