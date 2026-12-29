#!/bin/bash
# Prints a stack output: scripts/out.sh WorkerGroup
set -euo pipefail
. "$(dirname "$0")/settings.sh"
aws cloudformation describe-stacks --region "$AWS_REGION" --stack-name "$ELRIO_STACK" \
  --query "Stacks[0].Outputs[?OutputKey=='$1'].OutputValue" --output text
