#!/bin/bash
# Ends a worker machine that has been up for a day, but lets the steps it is
# running finish first. systemd runs this every 10 minutes from the 24th hour
# on (elrio-worker-age.timer, lib/elrio-stack.ts):
#   - the worker takes no more steps, and leaves once its last one is done,
#     which shuts the machine down (elrio-worker.service);
#   - the machine is tagged elrio-finishing, so that the pool leaves it be,
#     and starts another for the steps that wait (elrio pool);
#   - a worker that is still there with no step running for an hour is stuck:
#     the machine shuts down.
# After 3 days it shuts down whatever runs: set at boot, with shutdown.
set -uo pipefail
state=${ELRIO_RUN_DIR:-/run/elrio}
mkdir -p "$state"
pid=$(systemctl show -p MainPID --value elrio-worker)
if [ "${pid:-0}" = 0 ]; then
  shutdown -h now
  exit
fi
# Asked each time, in case AWS did not answer the last time.
aws ec2 create-tags --region "$AWS_REGION" --resources "$INSTANCE_ID" --tags Key=elrio-finishing,Value=true \
  || echo "could not tag this machine as finishing its steps" >&2
if [ ! -e "$state/finishing" ]; then
  # Asks it to finish; a second time would change nothing.
  kill -TERM "$pid" && touch "$state/finishing"
fi
# Without an answer from Docker, nothing can be running well.
if [ -n "$(timeout 60 docker ps -q 2>/dev/null)" ]; then
  echo 0 > "$state/quiet"
  exit
fi
quiet=$(($(cat "$state/quiet" 2>/dev/null || echo 0) + 1))
echo "$quiet" > "$state/quiet"
if [ "$quiet" -gt 6 ]; then
  echo "no step has run for an hour, and the worker is still here: shutting down" >&2
  shutdown -h now
fi
