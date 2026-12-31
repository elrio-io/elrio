# Counting reads

A pipeline with two short Python scripts, for learning. [count.py](scripts/count.py) counts
the reads of each sample, and [combine.py](scripts/combine.py) puts the counts in one table.
[Turn your scripts into a pipeline](../../docs/write-a-pipeline.md) builds it step by step.

From the root of the repository:

```sh
elrio pipelines add reads ./examples/reads --version 1.0
elrio run reads
```

The reads are made up. The table should say 143 for kidney_1, 120 for liver_1 and 95 for
liver_2.
