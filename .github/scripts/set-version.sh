#!/usr/bin/env bash
# Stamp a version into the working tree for a build. Not meant to be committed: main stays at
# 0.0.0-dev, and tags record what was released.
#
# Usage: set-version.sh X.Y.Z
set -euo pipefail
cd "$(dirname "$0")/../.."

version="$1"
dev='0\.0\.0-dev'
sed -i "s/^version = \"$dev\"$/version = \"$version\"/" Cargo.toml Cargo.lock
sed -i -E "s/^(version|appVersion): \"$dev\"$/\1: \"$version\"/" charts/ruckus/Chart.yaml

if grep -nE "$dev" Cargo.toml Cargo.lock charts/ruckus/Chart.yaml; then
  echo "Some versions were not replaced" >&2
  exit 1
fi
[ "$(grep -c "^version = \"$version\"$" Cargo.toml)" = 1 ]
