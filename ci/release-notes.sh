#!/usr/bin/env bash
# Usage: ci/release-notes.sh [<changelog>]   (default: CHANGELOG.md)
# Prints the release notes of the root Cargo.toml's version: its CHANGELOG section, from the line
# that starts "## <version> " up to the next "## " heading. Fails when the section is missing or
# empty, so a manual run of release.yml catches it before the tag does.
set -euo pipefail
cd "$(dirname "$0")/.."
changelog=${1:-CHANGELOG.md}
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
# The first heading with a title, up to the next heading; the section fails without a body.
awk -v h="## $version " '
  on && /^## / { exit }
  on { print; if (/[^[:space:]]/) body = 1 }
  !on && index($0, h) == 1 && substr($0, length(h) + 1) ~ /[^[:space:]]/ { on = 1 }
  END { exit !body }' "$changelog" || {
  echo "release-notes: no section '## $version <title>' in $changelog" >&2
  exit 1
}
