#!/usr/bin/env bash
set -euo pipefail

config="${VERCTL_CONFIG:-.ctl/ver.yaml}"
if [ ! -f "$config" ]; then
  echo "no $config: semver needs a release config" >&2
  exit 1
fi
exec verctl semver
