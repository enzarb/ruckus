#!/usr/bin/env bash
# Tests next-version.sh in a throwaway repository.
set -euo pipefail
script="$(cd "$(dirname "$0")" && pwd)/next-version.sh"
repo="$(mktemp -d)"
trap 'rm -rf "$repo"' EXIT
cd "$repo"
export GIT_CONFIG_GLOBAL=/dev/null GIT_AUTHOR_NAME=t GIT_AUTHOR_EMAIL=t@example.com
export GIT_COMMITTER_NAME=t GIT_COMMITTER_EMAIL=t@example.com
git init -q -b main

commit() { # path, message
  mkdir -p "$(dirname "$1")"
  echo "$RANDOM$RANDOM" >>"$1"
  git add -A
  git commit -qm "$2"
}
expect() { # expected version, what is tested, arguments
  local got
  got="$("$script" "${@:3}")"
  if [ "$got" != "$1" ]; then
    echo "FAIL: $2: expected '$1', got '$got'" >&2
    exit 1
  fi
  echo "ok: $2"
}

commit crates/a.rs "Initial"
if "$script" 2>/dev/null; then echo "FAIL: no tag must be an error" >&2; exit 1; fi
git tag v0.1.0
expect "" "nothing changed"
expect 0.1.1 "a forced patch" patch
commit README.md "Docs"
commit crates/README.md "More docs"
commit .github/workflows/ci.yml "feat: CI"
expect "" "docs and CI do not release"
commit crates/a.rs "Fix a thing"
expect 0.1.1 "any other change is a patch"
commit web/a.ts "feat(web): a page"
expect 0.2.0 "a feature is a minor"
commit charts/a.yaml "feat!: rename a value"
expect 0.2.0 "a breaking change before 1.0 is a minor"
git tag v0.10.0
git tag v0.9.0
git tag v2.0.0-rc.1
commit crates/a.rs "fix: b"
expect 0.10.1 "versions sort numerically and prereleases are ignored"
git tag v1.2.3
commit crates/a.rs "$(printf 'Change b\n\nBREAKING CHANGE: b is gone')"
expect 2.0.0 "a breaking change after 1.0 is a major"
git revert --no-edit HEAD >/dev/null
expect "" "a reverted change does not release"
