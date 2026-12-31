# Why elrio works this way

You don't need this page to use elrio. It gives the reasons behind the choices that people
ask about, and what each one costs.

## Every run repeats every step

Many workflow engines skip a step if nothing about it seems to have changed. elrio did too
at first, and we took it out. Some tools give a slightly different answer each time, and
skipping hides that. The result in front of you may also come from a run you have never
heard of. If you repeat an analysis to check it, elrio really repeats it.

This costs computer time. To save it, name the run to reuse, with `--reuse-from`. The new
run then records where each result came from.

elrio compares the contents of files to decide what can be kept, so moving or copying a file
changes nothing. If a step runs again and writes exactly the same files as before, the steps
after it can still be kept.

## Steps can't reach the internet

A step that downloads the latest gene annotation gives one answer today and another next
month, and nothing in the pipeline shows why. It also fails on the day the website is down.
In elrio, that file has to be an input, so it is copied and recorded like any other.

## Inputs are copied first

The owner of a public bucket can change or delete a file at any time. If your run read it
there, last month's analysis might not run again. So elrio copies every input into its own
storage. The first run waits for that: in one RNA-seq run, four machines copied 98 GB in
about 11 minutes. Later runs use the same copy.

## A step can only read what it lists

If a script opens a file that the pipeline doesn't list, the step fails, even on your laptop
where the file exists. That is annoying once. Otherwise the pipeline would work until
somebody else runs it.

## A pipeline is a JSON file

elrio reads the whole file before anything runs. It can then find mistakes, draw the steps,
and say what a change would affect. A programming language would make that impossible to know
in advance.

We chose JSON because AI agents write it well, and because editors can check it as you type.
It is longer than other formats and can't have comments. The scientific part stays in your
own scripts.

## The web pages and the engine are one program

The person who started elrio had built web pages around a workflow engine several times, for
different teams. Each needed much the same: choose files, check the samplesheet, start, and
open the report. Because elrio also runs the machines, it can tell a script's error from a
lack of memory or a machine that AWS took away.

## Half-finished files don't count

A step writes to a temporary folder. elrio copies the files into storage once the step has
succeeded and every promised file is there. Otherwise a crash could leave a BAM file that
looks complete and is missing its last chromosome, and the next step would read it without
complaint.

In a command such as `bwa mem … | samtools sort …`, the step fails if either tool does. If
only the last tool counted, a crash in `bwa` would leave a BAM file with half the reads. The
cost is that a harmless `grep` that finds nothing also counts as a failure.

## The history can't be edited

elrio records every run, file and sign-off in a database that refuses to change or delete an
entry. So the history still says what happened, even if someone would like it not to. That
database is Postgres, which is why you need Docker on your laptop: elrio starts it there for
you.

Each file is stored under a code computed from its contents. If a single byte changes, the
code no longer matches, and elrio refuses the file.

## elrio runs its own machines on AWS

AWS Batch could choose a machine for each step, but it doesn't know which files a machine
already has. elrio gives a step to a machine that has its files, where it can. In a small
test, two machines downloaded 76 bytes this way, and at least 1.9 MB without it. A 30 GB
genome index makes the difference larger.

The machines are spot machines, which cost much less and can be taken away at any time. When
that happens, the step runs again on another one.

When several runs share the machines, each gets a share. In a simulation, a run of 6 samples
that started during a run of 96 finished in 3.5 hours, where it would have taken 7.1. The
large one took 8.2 hours, where it would have taken 7.8.

## Agents ask, and people sign off

An agent that starts a run spends your money, so it asks first. Most teams will probably want
to let agents do more, and [that is planned](https://github.com/elrio-io/elrio/issues/100).
We start strict because it is easier to allow more later than to undo what an agent did.

## Packages come from conda

Nix pins software more exactly than pixi and conda do. We chose conda because it has more of
the packages that biologists use, and because its errors are easier to act on.

For how all this is built, read [ARCHITECTURE.md](../ARCHITECTURE.md).
