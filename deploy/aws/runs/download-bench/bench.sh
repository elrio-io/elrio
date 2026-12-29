#!/bin/bash
# Runs on one worker, as root: how fast can this machine copy the nf-core
# read files, and why did elrio fail to on 2026-10-23? See README.md.
#   bash bench.sh <bucket>
# Results go to ./results/ and, after each phase, to s3://<bucket>/runs/download-bench/results/.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
bucket=$1
out=$here/results
mkdir -p "$out"
upload() { aws s3 cp --quiet --recursive "$out" "s3://$bucket/runs/download-bench/results/"; }

# The worker service shuts the machine down when it stops or idles out.
# Keep the machine, stop the service, and end the machine within an hour
# whatever happens.
mkdir -p /etc/systemd/system/elrio-worker.service.d
printf '[Service]\nExecStopPost=\n' > /etc/systemd/system/elrio-worker.service.d/bench.conf
systemctl daemon-reload
systemctl stop elrio-worker
shutdown -h +60

# elrio's settings, but a local store and a database of its own, so neither
# the shared store nor the shared history gets bench runs.
set -a
. /etc/elrio/env
set +a
unset ELRIO_CAS ELRIO_SCALE_CMD
docker rm -f bench-db >/dev/null 2>&1
docker run -d --name bench-db -e POSTGRES_PASSWORD=bench -p 5434:5432 postgres:17 >/dev/null
for _ in $(seq 1 60); do docker exec bench-db pg_isready -q -U postgres && break; sleep 1; done
export ELRIO_DB=postgres://postgres:bench@localhost:5434/postgres?sslmode=disable

# Every 5 s: time, bytes written to the root disk, bytes received.
disk=$(lsblk -no PKNAME "$(findmnt -no SOURCE /)" | head -1)
iface=$(ip route get 1.1.1.1 | awk '{for (i = 1; i < NF; i++) if ($i == "dev") print $(i + 1)}')
sampler() {
  while :; do
    echo "$(date +%s) $(awk -v d="$disk" '$3 == d { print $10 * 512 }' /proc/diskstats) $(awk -v i="$iface:" '$1 == i { print $2 }' /proc/net/dev)"
    sleep 5
  done
}

# phase <name> <command...>: runs the command, with samples, timing and exit code.
phase() {
  local name=$1
  shift
  sampler > "$out/$name.samples" &
  local s=$!
  local t0
  t0=$(date +%s)
  "$@" > "$out/$name.out" 2> "$out/$name.err"
  local code=$?
  kill "$s" 2>/dev/null
  echo "phase=$name exit=$code seconds=$(($(date +%s) - t0))" | tee -a "$out/summary.txt"
  upload
}

{
  echo "date=$(date -u +%FT%TZ)"
  echo "instance=$(curl -s -H "X-aws-ec2-metadata-token: $(curl -s -X PUT -H 'X-aws-ec2-metadata-token-ttl-seconds: 60' http://169.254.169.254/latest/api/token)" http://169.254.169.254/latest/meta-data/instance-type)"
  echo "disk=$disk iface=$iface cpus=$(nproc) elrio=$(elrio --version)"
} > "$out/summary.txt"

# 1. The disk alone: 8 GiB written straight to it.
phase disk dd if=/dev/zero of=/var/lib/bench.dd bs=1M count=8192 oflag=direct
rm -f /var/lib/bench.dd

# 2. One read file with the AWS command-line tool (parallel range requests).
phase awscli aws s3 cp --region eu-west-1 --no-progress \
  s3://ngi-igenomes/test-data/rnaseq/SRX1603392_T1_2.fastq.gz /var/lib/bench.cp
rm -f /var/lib/bench.cp

# 3 and 4. elrio copying one read file, then four at once, as in the run.
for n in one four; do
  phase "elrio-$n" elrio --store "/var/lib/bench-$n" --json run -j 4 "$here/$n.json"
  elrio --store "/var/lib/bench-$n" --json watch > "$out/elrio-$n.events.jsonl" 2>&1
  rm -rf "/var/lib/bench-$n"
done
upload
echo done | tee -a "$out/summary.txt"
