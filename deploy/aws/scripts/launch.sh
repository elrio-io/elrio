#!/bin/bash
# Starts `elrio run --workers` on the orchestrator as its own systemd unit, so
# it outlives the SSM command that launched it (SSM kills everything a
# command started when the command ends or times out).
#   scripts/launch.sh /root/batch-2026-11-02 rnaseq --samplesheet s3://… --genome s3://… --gtf s3://…
#   scripts/launch.sh /root/rnaseq --lockfile lock.json
# A pipeline's name runs its default version from the catalogue (rnaseq@1.1 for
# another); <dir> then only holds the run's output, and is created.
# Output: <dir>/run.json (report) and <dir>/run.log; progress: scripts/orch.sh 'cd <dir>; elrio status'
set -euo pipefail
here=$(dirname "$0")
dir=$1
shift
args=$(python3 -c 'import shlex, sys; print(" ".join(shlex.quote(a) for a in sys.argv[1:]))' "$@")
"$here/orch.sh" "mkdir -p $dir && cd $dir && date -u +%s > started && systemd-run --unit elrio-run-\$(date +%s) --working-directory=$dir -p StandardOutput=truncate:$dir/run.json -p StandardError=truncate:$dir/run.log /usr/local/bin/elrio-env elrio run --workers --json $args"
