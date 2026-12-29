#!/bin/bash
# Lists everything still tagged project=elrio, and running elrio machines.
# After an install is removed completely (README.md) this prints nothing but the header lines.
set -euo pipefail
. "$(dirname "$0")/settings.sh"
P=(--region "$AWS_REGION")
echo "== running instances tagged project=elrio"
aws ec2 describe-instances "${P[@]}" --filters Name=tag:project,Values=elrio Name=instance-state-name,Values=pending,running,stopping,stopped \
  --query 'Reservations[].Instances[].[InstanceId,InstanceType,State.Name]' --output text
echo "== all resources tagged project=elrio"
aws resourcegroupstaggingapi get-resources "${P[@]}" --tag-filters Key=project,Values=elrio --query 'ResourceTagMappingList[].ResourceARN' --output text | tr '\t' '\n'
