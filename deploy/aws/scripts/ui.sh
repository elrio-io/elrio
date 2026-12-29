#!/bin/bash
# Opens elrio's user interface from this laptop (ARCHITECTURE.md §15): it
# forwards a local port to `elrio serve` on the orchestrator through Session
# Manager, so nothing is reachable from the internet. Needs the Session
# Manager plugin for the AWS CLI. Leave it running; Ctrl-C closes it.
#   scripts/ui.sh [local port, default 8080]
set -euo pipefail
. "$(dirname "$0")/settings.sh"
here=$(dirname "$0")
id=$("$here/out.sh" OrchestratorId)
port=${1:-8080}
echo "elrio's interface: open http://localhost:$port (Ctrl-C to close)"
exec aws ssm start-session --region "$AWS_REGION" --target "$id" \
  --document-name AWS-StartPortForwardingSession \
  --parameters "portNumber=8080,localPortNumber=$port"
