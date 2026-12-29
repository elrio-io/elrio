#!/bin/bash
# Runs a shell command on the orchestrator (as root, with the elrio environment)
# and prints its output: scripts/orch.sh 'elrio db ping'
# For an interactive shell instead: aws ssm start-session --target "$(scripts/out.sh OrchestratorId)"
set -euo pipefail
. "$(dirname "$0")/settings.sh"
here=$(dirname "$0")
id=$("$here/out.sh" OrchestratorId)
# Parameters as JSON, with the command shell-quoted once for `bash -c`.
params=$(python3 -c 'import json, shlex, sys; print(json.dumps({"commands": ["cloud-init status --wait >/dev/null; cd /root && /usr/local/bin/elrio-env bash -c " + shlex.quote(sys.argv[1])]}))' "$1")
cmd=$(aws ssm send-command --region "$AWS_REGION" --instance-ids "$id" \
  --document-name AWS-RunShellScript --timeout-seconds 3600 --parameters "$params" \
  --query Command.CommandId --output text)
while :; do
  status=$(aws ssm get-command-invocation --region "$AWS_REGION" \
    --command-id "$cmd" --instance-id "$id" --query Status --output text 2>/dev/null || echo Pending)
  case $status in Pending|InProgress|Delayed) sleep 3 ;; *) break ;; esac
done
aws ssm get-command-invocation --region "$AWS_REGION" --command-id "$cmd" --instance-id "$id" \
  --query '[StandardOutputContent,StandardErrorContent]' --output text
[ "$status" = Success ]
