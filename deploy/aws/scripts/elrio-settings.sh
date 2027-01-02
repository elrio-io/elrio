#!/bin/bash
# Writes the install's settings that can change while the server machine
# runs, from the machine's own tags, where AWS puts them (lib/elrio-stack.ts):
#   elrio-max-workers  the most worker machines at once
#   elrio-largest-worker-gb  the largest worker machine that may start
#   elrio-logins       true or false
#   elrio-address      the public address, or none
#   elrio-sign-in-front  the command line's own client at the sign-in service,
#                      if the load balancer checks sign-ins, or none
#   elrio-data-buckets  the team's own buckets, with spaces between, or none
# Run at first boot, and by `elrio cloud upgrade` after it changes one. It
# writes /etc/elrio/pool.json (elrio-pool) and serve.env (elrio-serve.service).
# Anything missing or odd stops it before it writes, so that a setting it
# cannot read never turns logins off.
#   elrio-settings tag NAME   prints one tag
set -euo pipefail
etc=${ELRIO_ETC:-/etc/elrio}
metadata=http://169.254.169.254/latest
token=$(curl -sf -X PUT "$metadata/api/token" -H "X-aws-ec2-metadata-token-ttl-seconds: 60")
tag() { curl -sf -H "X-aws-ec2-metadata-token: $token" "$metadata/meta-data/tags/instance/$1"; }
if [ "${1:-}" = tag ]; then tag "$2"; exit; fi

workers=$(tag elrio-max-workers)
largest=$(tag elrio-largest-worker-gb)
logins=$(tag elrio-logins)
address=$(tag elrio-address)
front=$(tag elrio-sign-in-front)
buckets=$(tag elrio-data-buckets)
odd() { echo "elrio-settings: $1; nothing changed" >&2; exit 1; }
[[ $workers =~ ^[0-9]+$ ]] || odd "the most workers is not a number: $workers"
[[ $largest =~ ^[0-9]+$ ]] || odd "the largest worker is not a number: $largest"
[[ $logins == true || $logins == false ]] || odd "logins is neither true nor false: $logins"
[[ $address =~ ^[A-Za-z0-9.-]+$ ]] || odd "not an address: $address"
[[ $front =~ ^[A-Za-z0-9]+$ ]] || odd "not a client: $front"
[[ $buckets =~ ^[a-z0-9.-]+(\ [a-z0-9.-]+)*$ ]] || odd "not buckets' names: $buckets"
[[ $buckets == none || $logins == true ]] || odd "your own buckets need logins"
[[ $address == none || $logins == true ]] || odd "a public address needs logins"

listen=127.0.0.1:8080 site=http://localhost:8080
if [ "$address" != none ]; then listen=0.0.0.0:8080 site=https://$address; fi
args=
if [ "$logins" = true ]; then args="$(cat "$etc/sign-in") --address $site"; fi
if [ "$logins" = true ] && [ "$front" != none ]; then args="$args --sign-in-front $front"; fi
if [ "$buckets" != none ]; then args="$args --data-buckets ${buckets// /,}"; fi
python3 - "$etc" "$workers" "$largest" <<'PY'
import json, sys
etc, workers, largest = sys.argv[1:]
pool = json.load(open(f"{etc}/pool.base.json"))
pool["max_workers"] = int(workers)
pool["largest_worker_gb"] = int(largest)
json.dump(pool, open(f"{etc}/pool.json.new", "w"))
PY
printf "ELRIO_SERVE_ARGS='%s'\nELRIO_SERVE_LISTEN='%s'\n" "$args" "$listen" > "$etc/serve.env.new"
mv "$etc/pool.json.new" "$etc/pool.json"
mv "$etc/serve.env.new" "$etc/serve.env"
