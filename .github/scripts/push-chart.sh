#!/usr/bin/env bash
# Package charts/ruckus and push it to enzarb.io. Without a version, the chart's own is used.
#
# Usage: push-chart.sh [version]
set -euo pipefail
cd "$(dirname "$0")/../.."

version="${1:-$(awk -F'"' '/^version:/ { print $2; exit }' charts/ruckus/Chart.yaml)}"
out="$(mktemp -d)"
ca=()
if [ -f /etc/docker/certs.d/enzarb.io/ca.crt ]; then
  ca=(--ca-file /etc/docker/certs.d/enzarb.io/ca.crt)
fi
mise x helm -- helm package charts/ruckus --version "$version" --destination "$out"
mise x helm -- helm push "$out/ruckus-$version.tgz" "oci://${REGISTRY_PATH:?}/charts" "${ca[@]}"
