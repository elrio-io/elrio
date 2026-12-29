# Loads this laptop's settings for the scripts here from deploy/aws/settings.env,
# if there is one (README.md, The helper scripts): which AWS profile, region
# and install. Sourced by the scripts: . "$(dirname "$0")/settings.sh"
# The file is never committed; copy settings.example.env to start it.
settings=${ELRIO_SETTINGS:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/settings.env}
if [ -f "$settings" ]; then
  set -a
  # shellcheck disable=SC1090
  . "$settings"
  set +a
fi
export AWS_REGION=${AWS_REGION:-eu-west-1}
export ELRIO_STACK=${ELRIO_STACK:-Elrio}
