#!/usr/bin/env bash
# Print the version to release from HEAD, or nothing when no shipped file changed since the last
# release. The last vX.Y.Z tag is the only record of the current version.
#
# Usage: next-version.sh [auto|patch|minor|major]
#   auto: a breaking change (`feat!: …` or a `BREAKING CHANGE:` line) raises major, or minor before
#   1.0; `feat: …` raises minor; anything else raises patch. The other values force a release.
set -euo pipefail

bump="${1:-auto}"
case "$bump" in auto | patch | minor | major) ;; *)
  echo "Unknown bump '$bump'" >&2
  exit 2
  ;;
esac

# What goes into the binary, the images or the chart.
shipped=(crates web charts deploy/docker Cargo.toml Cargo.lock .dockerignore ':(exclude,glob)**/*.md')

last="$(git tag --list 'v*' --merged HEAD | grep -xE 'v[0-9]+\.[0-9]+\.[0-9]+' | sort -V | tail -n 1 || true)"
if [ -z "$last" ]; then
  echo "No vX.Y.Z tag found (is this a shallow clone?)" >&2
  exit 1
fi

if [ "$bump" = auto ]; then
  if git diff --quiet "$last" HEAD -- "${shipped[@]}"; then
    exit 0
  fi
  subjects="$(git log --format=%s "$last..HEAD" -- "${shipped[@]}")"
  messages="$(git log --format=%B "$last..HEAD" -- "${shipped[@]}")"
  if grep -qE '^[a-z]+(\([^)]*\))?!: ' <<<"$subjects" || grep -qE '^BREAKING[ -]CHANGE: ' <<<"$messages"; then
    bump=major
    [[ "$last" == v0.* ]] && bump=minor
  elif grep -qE '^feat(\([^)]*\))?: ' <<<"$subjects"; then
    bump=minor
  else
    bump="patch"
  fi
fi

IFS=. read -r major minor patch <<<"${last#v}"
case "$bump" in
major) echo "$((major + 1)).0.0" ;;
minor) echo "$major.$((minor + 1)).0" ;;
patch) echo "$major.$minor.$((patch + 1))" ;;
esac
