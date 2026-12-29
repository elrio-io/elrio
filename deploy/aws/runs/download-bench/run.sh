#!/bin/bash
# Starts one spot worker, runs bench.sh on it, fetches the results into
# ./results/, and terminates the worker. About 20 minutes of one worker.
#   cd deploy/aws && AWS_PROFILE=<profile> runs/download-bench/run.sh
set -euo pipefail
cd "$(dirname "$0")/../.."
here=runs/download-bench
region=eu-west-1
bucket=$(scripts/out.sh BucketName)

aws s3 cp --quiet --recursive "$here" "s3://$bucket/runs/download-bench/code/" --exclude 'results/*'
aws s3 rm --quiet --recursive "s3://$bucket/runs/download-bench/results/"

workers() {
  aws ec2 describe-instances --region "$region" \
    --filters Name=tag:elrio-pool,Values=elrio Name=instance-state-name,Values=pending,running \
    --query 'Reservations[].Instances[].InstanceId' --output text
}
if [ -n "$(workers)" ]; then
  echo "a worker is already running; stop it first (scripts/workers.sh 0)" >&2
  exit 1
fi
scripts/workers.sh 1 >/dev/null
id=$(workers)
echo "worker $id"
trap 'scripts/workers.sh 0 >/dev/null; echo "worker $id terminated"' EXIT

for _ in $(seq 1 60); do
  ping=$(aws ssm describe-instance-information --region "$region" \
    --filters "Key=InstanceIds,Values=$id" --query 'InstanceInformationList[0].PingStatus' --output text)
  [ "$ping" = Online ] && break
  sleep 10
done
[ "$ping" = Online ] || { echo "worker never reached Session Manager" >&2; exit 1; }

script="cloud-init status --wait >/dev/null; mkdir -p /root/bench && aws s3 cp --quiet --recursive s3://$bucket/runs/download-bench/code/ /root/bench/ && bash /root/bench/bench.sh $bucket"
params=$(python3 -c 'import json, sys; print(json.dumps({"commands": [sys.argv[1]], "executionTimeout": ["3600"]}))' "$script")
cmd=$(aws ssm send-command --region "$region" --instance-ids "$id" --document-name AWS-RunShellScript \
  --timeout-seconds 600 --parameters "$params" --query Command.CommandId --output text)
echo "command $cmd"
# Only "not delivered yet" means wait; any other error stops the script.
while :; do
  if status=$(aws ssm get-command-invocation --region "$region" --command-id "$cmd" \
    --instance-id "$id" --query Status --output text 2>&1); then
    case $status in Pending | InProgress | Delayed) ;; *) break ;; esac
  else
    case $status in *InvocationDoesNotExist*) ;; *) echo "$status" >&2; exit 1 ;; esac
  fi
  sleep 15
done
echo "status $status"
mkdir -p "$here/results"
aws s3 cp --quiet --recursive "s3://$bucket/runs/download-bench/results/" "$here/results/"
cat "$here/results/summary.txt"
