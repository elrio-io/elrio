#!/bin/bash
# Launches workers now, up to N in all: scripts/workers.sh 2
# They end themselves after 15 idle minutes. scripts/workers.sh 0 terminates all.
set -euo pipefail
"$(dirname "$0")/orch.sh" "elrio-pool set $1 && elrio-pool list"
