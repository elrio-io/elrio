# Copying large files to a worker

On 23 October 2026 two RNA-seq runs failed while copying four read files of about 8 GB
each from S3. We measured why on one AWS worker, a machine with 8 CPUs, 32 GB of memory
and a standard 200 GB disk (gp3).

| | Before the fix | After |
|---|---|---|
| Writing 8 GiB straight to the disk | 65 s | 65 s |
| One 7.7 GB file, AWS command line | 25 s | 38 s |
| One 7.7 GB file, elrio | 97 s | 91 s |
| Four files, 34 GB, elrio | Failed after 182 s | 267 s |

The disk writes 125 MiB a second. Four downloads share that, so 34 GB needs about four
and a half minutes. The library elrio uses for S3 gave up on any download that took more
than three minutes, even while data was still arriving.

So elrio has no limit on how long a copy takes. It stops one only when no data has
arrived for 60 seconds.

The table also shows something we haven't fixed. elrio downloads each file in one
stream, at about 85 MiB a second, while the AWS command line uses several at once and
reached 350 MiB a second. With a faster disk, elrio could copy large files several times
faster.

The first measurement was on an m5.2xlarge and the second on an m5a.2xlarge, because AWS
chose the machine. The readings, one every five seconds, are in
[results-before-fix](results-before-fix/) and [results](results/).

## Repeat it

From `deploy/aws`, with an install in your account:

```sh
AWS_PROFILE=<profile> runs/download-bench/run.sh
```

This starts one spot worker for about 20 minutes and ends it, even if something fails.
The worker also ends itself after an hour.
