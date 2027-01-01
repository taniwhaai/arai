#!/usr/bin/env bash
# Start a Linux release binary inside each given distribution image.
# Usage: check-linux-start.sh <binary> <image>...
set -euo pipefail

binary=$(realpath "$1")
shift
if [ "$#" -eq 0 ]; then
  echo "::error::No distribution given to start $(basename "$binary") on."
  exit 1
fi
for image in "$@"; do
  echo "Starting $(basename "$binary") on $image"
  if ! docker run --rm --volume "$binary:/arai:ro" "$image" /arai --version; then
    echo "::error::$(basename "$binary") does not start on $image."
    exit 1
  fi
done
